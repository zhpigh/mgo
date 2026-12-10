//! Native `winit` desktop window & input event loop.
//!
//! Handles HiDPI scale-factor-aware pointer hit-testing and drag forwarding (0ms human
//! preemption via device WS), keyboard shortcuts (`Cmd/Ctrl+T` Take Over, `Cmd/Ctrl+R`
//! Release, `Cmd/Ctrl+H` Home, `Escape` Back, `Tab` cycle focus), and clean session
//! teardown on window exit.

use crate::client::{DaemonClientHandle, TileSnapshot};
use crate::layout::{TileLayout, TileSpec, compute_grid_layout, hit_test_physical};
use crate::renderer::GpuRenderer;
use mgo_core::HumanInputEvent;
use std::sync::Arc;
use tokio::time::Duration;
use tracing::{error, info, warn};
use winit::application::ApplicationHandler;
use winit::dpi::LogicalSize;
use winit::event::{ElementState, KeyEvent, Modifiers, MouseButton, WindowEvent};
use winit::event_loop::{ActiveEventLoop, EventLoop};
use winit::keyboard::{Key, NamedKey};
use winit::window::{Window, WindowAttributes, WindowId};

#[derive(Debug, Clone, Copy)]
pub enum UserWakeEvent {
    Redraw,
}

pub struct DesktopAppConfig {
    pub daemon_url: String,
    pub window_title: String,
    pub poll_interval_ms: u64,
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
    let client = DaemonClientHandle::spawn(
        &rt,
        cfg.daemon_url.clone(),
        Duration::from_millis(cfg.poll_interval_ms.max(200)),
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
        dragging_device: None,
        cursor_phys: (0.0, 0.0),
        modifiers: Modifiers::default(),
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
    dragging_device: Option<String>,
    cursor_phys: (f64, f64),
    modifiers: Modifiers,
    cleaned_up: bool,
}

impl MirrorApp {
    fn logical_viewport(&self) -> (f32, f32, f64) {
        let Some(win) = &self.window else {
            return (1100.0, 760.0, 1.0);
        };
        let sf = win.scale_factor().max(0.5);
        let size = win.inner_size();
        (
            (size.width as f64 / sf) as f32,
            (size.height as f64 / sf) as f32,
            sf,
        )
    }

    fn refresh_layout(&mut self) {
        self.tiles = self.client.snapshots();
        let (vw, vh, _) = self.logical_viewport();
        let specs: Vec<TileSpec> = self
            .tiles
            .iter()
            .map(|t| TileSpec {
                device_id: t.descriptor.id.clone(),
                device_width: t
                    .latest_frame
                    .as_ref()
                    .map(|f| f.width)
                    .unwrap_or(t.descriptor.width)
                    .max(1),
                device_height: t
                    .latest_frame
                    .as_ref()
                    .map(|f| f.height)
                    .unwrap_or(t.descriptor.height)
                    .max(1),
                is_desktop: t.is_desktop(),
            })
            .collect();
        self.layouts = compute_grid_layout(vw, vh, &specs);

        // Keep focused_device valid or default to first tile.
        if let Some(ref cur) = self.focused_device {
            if !self.tiles.iter().any(|t| t.descriptor.id == *cur) {
                self.focused_device = self.tiles.first().map(|t| t.descriptor.id.clone());
            }
        } else if let Some(first) = self.tiles.first() {
            self.focused_device = Some(first.descriptor.id.clone());
        }
    }

    fn handle_pointer_button(&mut self, state: ElementState) {
        let (_, _, sf) = self.logical_viewport();
        match state {
            ElementState::Pressed => {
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
                    }
                    if let Some(w) = &self.window {
                        w.request_redraw();
                    }
                }
            }
            ElementState::Released => {
                if let Some(dev_id) = self.dragging_device.take()
                    && let Some(tile) = self.layouts.iter().find(|l| l.device_id == dev_id)
                {
                    let (lx, ly) = crate::layout::physical_to_logical(
                        self.cursor_phys.0,
                        self.cursor_phys.1,
                        sf,
                    );
                    let (dx, dy) = crate::layout::map_logical_to_device(tile, lx, ly);
                    let _ = self
                        .client
                        .send_input(&dev_id, HumanInputEvent::PointerUp { x: dx, y: dy });
                }
            }
        }
    }

    fn handle_pointer_move(&mut self, phys_x: f64, phys_y: f64) {
        self.cursor_phys = (phys_x, phys_y);
        if let Some(dev_id) = &self.dragging_device {
            let (_, _, sf) = self.logical_viewport();
            if let Some(tile) = self.layouts.iter().find(|l| l.device_id == *dev_id) {
                let (lx, ly) = crate::layout::physical_to_logical(phys_x, phys_y, sf);
                let (dx, dy) = crate::layout::map_logical_to_device(tile, lx, ly);
                let _ = self
                    .client
                    .send_input(dev_id, HumanInputEvent::PointerMove { x: dx, y: dy });
            }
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
            if let Some(w) = &self.window {
                w.request_redraw();
            }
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
        let attrs = WindowAttributes::default()
            .with_title(self.title.clone())
            .with_inner_size(LogicalSize::new(1120.0_f64, 760.0_f64))
            .with_min_inner_size(LogicalSize::new(360.0_f64, 480.0_f64));
        match event_loop.create_window(attrs) {
            Ok(win) => {
                let win = Arc::new(win);
                match GpuRenderer::new(Arc::clone(&win)) {
                    Ok(renderer) => {
                        info!(adapter = %renderer.adapter_name(), "mgo-desktop window ready");
                        self.renderer = Some(renderer);
                        self.window = Some(win);
                        self.refresh_layout();
                        if let Some(w) = &self.window {
                            w.request_redraw();
                        }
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
        if let Some(win) = &self.window {
            win.request_redraw();
        }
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
                if let Some(w) = &self.window {
                    w.request_redraw();
                }
            }
            WindowEvent::ModifiersChanged(mods) => {
                self.modifiers = mods;
            }
            WindowEvent::CursorMoved { position, .. } => {
                self.handle_pointer_move(position.x, position.y);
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
                if let Some(renderer) = &mut self.renderer {
                    match renderer.render(vw, vh, &self.tiles, &self.layouts, focused, connected) {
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
