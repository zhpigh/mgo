//! Native `winit` frameless transparent desktop window & input event loop.
//!
//! Renders an authentic Apple macOS iPhone Mirroring-style floating rounded phone window
//! with true alpha=0 transparent exterior, zero permanent traffic lights or square borders,
//! 0ms hardware OS touch-point cursor (`CustomCursor`), smooth top-28pt hover control pill,
//! macOS trackpad two-finger swipe gestures, HiDPI-accurate 0ms human preemption pointer/drag/key
//! forwarding, keyboard shortcuts (`Cmd/Ctrl+W/Q` close, `Cmd/Ctrl+T` takeover, `Cmd/Ctrl+R`
//! release, `Cmd/Ctrl+H` home, `Escape` back, `Tab` cycle focus), and clean daemon teardown on exit.

use crate::client::{DaemonClientHandle, TileSnapshot};
use crate::cursor::{CursorState, MirrorCursors, resolve_cursor_state};
use crate::layout::{
    PillAction, TileLayout, TileSpec, compute_grid_layout, compute_ideal_window_size,
    hit_test_physical, map_logical_to_device, physical_to_logical,
};
use crate::renderer::GpuRenderer;
use mgo_core::{ControlOwner, HumanInputEvent};
use std::sync::Arc;
use std::time::Instant;
use tokio::time::Duration;
use tracing::{error, info, warn};
use winit::application::ApplicationHandler;
use winit::dpi::LogicalSize;
use winit::event::{
    ElementState, KeyEvent, Modifiers, MouseButton, MouseScrollDelta, TouchPhase, WindowEvent,
};
use winit::event_loop::{ActiveEventLoop, EventLoop};
use winit::keyboard::{Key, NamedKey};
#[cfg(target_os = "macos")]
use winit::platform::macos::WindowAttributesExtMacOS;
#[cfg(target_os = "windows")]
use winit::platform::windows::WindowAttributesExtWindows;
#[cfg(target_os = "linux")]
use winit::platform::x11::WindowAttributesExtX11;
use winit::window::{Window, WindowAttributes, WindowId};

/// Canonical lowercase product & window display name across all platforms.
pub const APP_DISPLAY_NAME: &str = "mgo";

const PILL_FADE_IN_SECS: f32 = 0.14;
const PILL_FADE_OUT_SECS: f32 = 0.16;
const TRACKPAD_TRIGGER_THRESHOLD_PT: f32 = 26.0;
const TRACKPAD_END_MIN_PT: f32 = 12.0;
const TRACKPAD_COOLDOWN_MS: u128 = 400;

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

pub fn resolve_window_title(requested: &str) -> String {
    let trimmed = requested.trim();
    if trimmed.is_empty() {
        APP_DISPLAY_NAME.to_string()
    } else {
        trimmed.to_string()
    }
}

fn should_skip_redraw(width: u32, height: u32) -> bool {
    width == 0 || height == 0
}

#[derive(Debug, Default)]
struct TrackpadSwipeState {
    acc_dx: f32,
    acc_dy: f32,
    fired_in_gesture: bool,
    last_event_at: Option<Instant>,
    last_fired_at: Option<Instant>,
}

impl TrackpadSwipeState {
    fn reset(&mut self) {
        self.acc_dx = 0.0;
        self.acc_dy = 0.0;
        self.fired_in_gesture = false;
        self.last_event_at = None;
    }

    /// Consumes a scroll delta event and returns `Some((dx, dy))` at most once per two-finger flick.
    fn on_scroll(
        &mut self,
        dx: f32,
        dy: f32,
        phase: TouchPhase,
        now: Instant,
    ) -> Option<(f32, f32)> {
        // Reset stale state if a fresh scroll burst begins after a quiet gap.
        let gap_expired = self
            .last_event_at
            .is_some_and(|t| now.duration_since(t).as_millis() > TRACKPAD_COOLDOWN_MS);
        if phase == TouchPhase::Started || gap_expired {
            self.acc_dx = 0.0;
            self.acc_dy = 0.0;
            self.fired_in_gesture = false;
        }
        self.last_event_at = Some(now);

        match phase {
            TouchPhase::Started | TouchPhase::Moved => {
                if self.fired_in_gesture {
                    return None;
                }
                if self
                    .last_fired_at
                    .is_some_and(|t| now.duration_since(t).as_millis() < TRACKPAD_COOLDOWN_MS)
                {
                    return None;
                }
                self.acc_dx += dx;
                self.acc_dy += dy;
                if self.acc_dx.hypot(self.acc_dy) >= TRACKPAD_TRIGGER_THRESHOLD_PT {
                    let out = (self.acc_dx, self.acc_dy);
                    self.fired_in_gesture = true;
                    self.last_fired_at = Some(now);
                    self.acc_dx = 0.0;
                    self.acc_dy = 0.0;
                    return Some(out);
                }
                None
            }
            TouchPhase::Ended => {
                let out = if !self.fired_in_gesture
                    && self.acc_dx.hypot(self.acc_dy) >= TRACKPAD_END_MIN_PT
                    && self
                        .last_fired_at
                        .is_none_or(|t| now.duration_since(t).as_millis() >= TRACKPAD_COOLDOWN_MS)
                {
                    self.last_fired_at = Some(now);
                    Some((self.acc_dx, self.acc_dy))
                } else {
                    None
                };
                self.acc_dx = 0.0;
                self.acc_dy = 0.0;
                self.fired_in_gesture = false;
                out
            }
            TouchPhase::Cancelled => {
                self.reset();
                None
            }
        }
    }
}

/// Pure UI interaction state extracted so focus-loss, cursor-leave, and device-disconnect
/// cleanup can be exhaustively verified in unit tests without a display server.
struct InteractionState {
    cursor_state: CursorState,
    focused_device: Option<String>,
    hovered_top_device: Option<String>,
    pill_render_device: Option<String>,
    pill_opacity: f32,
    dragging_device: Option<String>,
    last_sent_move: Option<(i32, i32)>,
    trackpad: TrackpadSwipeState,
    modifiers: Modifiers,
}

impl Default for InteractionState {
    fn default() -> Self {
        Self {
            cursor_state: CursorState::Outside,
            focused_device: None,
            hovered_top_device: None,
            pill_render_device: None,
            pill_opacity: 0.0,
            dragging_device: None,
            last_sent_move: None,
            trackpad: TrackpadSwipeState::default(),
            modifiers: Modifiers::default(),
        }
    }
}

impl InteractionState {
    /// Finalizes any active drag and clears transient hover/modifier/trackpad/cursor state on focus loss.
    /// Returns `Some((device_id, PointerUp))` if an active drag should be finalized on a live tile.
    fn on_focus_lost(
        &mut self,
        layouts: &[TileLayout],
        cursor_phys: (f64, f64),
        scale_factor: f64,
    ) -> (Option<(String, HumanInputEvent)>, bool) {
        let pointer_up = self.dragging_device.take().and_then(|dev_id| {
            let tile = layouts.iter().find(|l| l.device_id == dev_id)?;
            let (lx, ly) = physical_to_logical(cursor_phys.0, cursor_phys.1, scale_factor);
            let (dx, dy) = map_logical_to_device(tile, lx, ly);
            Some((dev_id, HumanInputEvent::PointerUp { x: dx, y: dy }))
        });
        self.last_sent_move = None;
        let had_hover = self.hovered_top_device.take().is_some();
        self.modifiers = Modifiers::default();
        self.trackpad.reset();
        self.cursor_state = CursorState::Outside;
        (pointer_up, had_hover)
    }

    /// Prunes references to disconnected devices from focus, hover, pill, drag, and trackpad state.
    /// Returns `true` if a removed device invalidated active drag/hover state and cursor should resync.
    fn prune_disconnected(&mut self, live_ids: &[&str]) -> bool {
        let mut invalidated = false;

        if let Some(ref cur) = self.focused_device {
            if !live_ids.contains(&cur.as_str()) {
                self.focused_device = live_ids.first().map(|s| (*s).to_string());
                self.trackpad.reset();
                invalidated = true;
            }
        } else if let Some(first) = live_ids.first() {
            self.focused_device = Some((*first).to_string());
        }

        if let Some(ref drag) = self.dragging_device
            && !live_ids.contains(&drag.as_str())
        {
            self.dragging_device = None;
            self.last_sent_move = None;
            self.trackpad.reset();
            invalidated = true;
        }

        if let Some(ref hov) = self.hovered_top_device
            && !live_ids.contains(&hov.as_str())
        {
            self.hovered_top_device = None;
            self.trackpad.reset();
            invalidated = true;
        }

        if let Some(ref pr) = self.pill_render_device
            && !live_ids.contains(&pr.as_str())
        {
            self.pill_render_device = None;
            self.pill_opacity = 0.0;
        }

        invalidated
    }
}

/// Converts a trackpad scroll vector `(dx, dy)` into device-pixel swipe endpoints `(x1, y1, x2, y2)`
/// aligned to the dominant axis for crisp iOS SpringBoard horizontal paging and vertical scrolling.
fn compute_trackpad_swipe_points(
    tile: &TileLayout,
    cursor_lx: f32,
    cursor_ly: f32,
    dx: f32,
    dy: f32,
) -> (i32, i32, i32, i32) {
    let w = tile.device_width.max(2) as f32;
    let h = tile.device_height.max(2) as f32;
    let (cur_x, cur_y) = map_logical_to_device(tile, cursor_lx, cursor_ly);

    if dx.abs() >= dy.abs() {
        let y = (cur_y as f32).clamp(h * 0.22, h * 0.78).round() as i32;
        if dx < 0.0 {
            // Trackpad swipe left -> gentle single-page right-to-left drag
            ((w * 0.72).round() as i32, y, (w * 0.28).round() as i32, y)
        } else {
            // Trackpad swipe right -> gentle single-page left-to-right drag
            ((w * 0.28).round() as i32, y, (w * 0.72).round() as i32, y)
        }
    } else {
        let x = (cur_x as f32).clamp(w * 0.20, w * 0.80).round() as i32;
        if dy < 0.0 {
            // Natural scroll down -> drag bottom-to-top
            (x, (h * 0.72).round() as i32, x, (h * 0.28).round() as i32)
        } else {
            // Natural scroll up -> drag top-to-bottom
            (x, (h * 0.28).round() as i32, x, (h * 0.72).round() as i32)
        }
    }
}

/// Advances the smooth top-pill opacity animation toward `target_visible` (`1.0` or `0.0`).
fn step_pill_opacity(current: f32, target_visible: bool, dt_secs: f32) -> f32 {
    let dt = dt_secs.clamp(0.0, 0.25);
    if target_visible {
        (current + dt / PILL_FADE_IN_SECS).min(1.0)
    } else {
        (current - dt / PILL_FADE_OUT_SECS).max(0.0)
    }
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
        title: resolve_window_title(&cfg.window_title),
        window: None,
        renderer: None,
        cursors: None,
        tiles: Vec::new(),
        layouts: Vec::new(),
        input: InteractionState::default(),
        pill_last_tick: Instant::now(),
        cursor_phys: (0.0, 0.0),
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
    cursors: Option<MirrorCursors>,
    tiles: Vec<TileSnapshot>,
    layouts: Vec<TileLayout>,
    input: InteractionState,
    pill_last_tick: Instant,
    cursor_phys: (f64, f64),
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

    fn apply_cursor_state(&mut self, next: CursorState) {
        if next == self.input.cursor_state {
            return;
        }
        self.input.cursor_state = next;
        if let (Some(win), Some(cursors)) = (&self.window, &self.cursors) {
            win.set_cursor(cursors.cursor_for(next));
        }
    }

    fn sync_cursor_at_logical(&mut self, lx: f32, ly: f32) {
        let next = resolve_cursor_state(
            &self.layouts,
            self.input.hovered_top_device.as_deref(),
            self.input.dragging_device.as_deref(),
            lx,
            ly,
        );
        self.apply_cursor_state(next);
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
        // aspect ratios change.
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

        let (vw, vh, sf) = self.logical_viewport();
        self.layouts = compute_grid_layout(vw, vh, &specs);

        let live_ids: Vec<&str> = self
            .tiles
            .iter()
            .map(|t| t.descriptor.id.as_str())
            .collect();
        if self.input.prune_disconnected(&live_ids) {
            let (lx, ly) = physical_to_logical(self.cursor_phys.0, self.cursor_phys.1, sf);
            self.sync_cursor_at_logical(lx, ly);
        }
    }

    fn handle_pointer_button(&mut self, event_loop: &ActiveEventLoop, state: ElementState) {
        let (_, _, sf) = self.logical_viewport();
        let (lx, ly) = physical_to_logical(self.cursor_phys.0, self.cursor_phys.1, sf);

        match state {
            ElementState::Pressed => {
                // 1. Top-28pt hover zone: pill buttons (Close / Control / Home) or drag floating window.
                if let Some(hov_id) = self.input.hovered_top_device.clone()
                    && let Some(tile_layout) = self.layouts.iter().find(|l| l.device_id == hov_id)
                {
                    self.input.focused_device = Some(hov_id.clone());
                    if let Some(action) = tile_layout.hit_test_pill(lx, ly) {
                        match action {
                            PillAction::Close => {
                                self.ensure_cleanup();
                                event_loop.exit();
                                return;
                            }
                            PillAction::ToggleControl => {
                                let is_human = self
                                    .tiles
                                    .iter()
                                    .find(|t| t.descriptor.id == hov_id)
                                    .is_some_and(|t| matches!(t.owner, ControlOwner::Human { .. }));
                                if is_human {
                                    self.client.release(&hov_id);
                                } else {
                                    self.client.takeover(&hov_id, "desktop_pill_takeover");
                                }
                                self.request_redraw_if_visible();
                                return;
                            }
                            PillAction::Home => {
                                let _ = self.client.send_input(
                                    &hov_id,
                                    HumanInputEvent::KeyPress {
                                        key: "Home".to_string(),
                                    },
                                );
                                self.request_redraw_if_visible();
                                return;
                            }
                            PillAction::DragWindow => {
                                if let Some(win) = &self.window {
                                    let _ = win.drag_window();
                                }
                                return;
                            }
                        }
                    }

                    if tile_layout.hover_zone.contains(lx, ly)
                        && tile_layout.contains_rounded_bezel(lx, ly)
                    {
                        if let Some(win) = &self.window {
                            let _ = win.drag_window();
                        }
                        return;
                    }
                }

                // 2. Inside live phone display -> start touch press/drag with active pressed cursor.
                if let Some(hit) =
                    hit_test_physical(&self.layouts, self.cursor_phys.0, self.cursor_phys.1, sf)
                {
                    self.input.focused_device = Some(hit.device_id.clone());
                    let in_rounded_screen = self
                        .layouts
                        .iter()
                        .find(|l| l.device_id == hit.device_id)
                        .is_some_and(|l| l.contains_rounded_screen(lx, ly));
                    if hit.in_screen && in_rounded_screen {
                        self.input.dragging_device = Some(hit.device_id.clone());
                        self.input.last_sent_move = Some((hit.device_x, hit.device_y));
                        self.apply_cursor_state(CursorState::TouchPressed);
                        let _ = self.client.send_input(
                            &hit.device_id,
                            HumanInputEvent::PointerDown {
                                x: hit.device_x,
                                y: hit.device_y,
                            },
                        );
                    } else if let Some(win) = &self.window {
                        // Dragging on the rounded metallic bezel repositions the floating phone cleanly.
                        let _ = win.drag_window();
                    }
                    self.request_redraw_if_visible();
                } else if let Some(win) = &self.window {
                    let _ = win.drag_window();
                }
            }
            ElementState::Released => {
                self.input.last_sent_move = None;
                if let Some(dev_id) = self.input.dragging_device.take()
                    && let Some(tile) = self.layouts.iter().find(|l| l.device_id == dev_id)
                {
                    let (dx, dy) = map_logical_to_device(tile, lx, ly);
                    let _ = self
                        .client
                        .send_input(&dev_id, HumanInputEvent::PointerUp { x: dx, y: dy });
                }
                self.sync_cursor_at_logical(lx, ly);
            }
        }
    }

    fn handle_pointer_move(&mut self, phys_x: f64, phys_y: f64) {
        self.cursor_phys = (phys_x, phys_y);
        let (_, _, sf) = self.logical_viewport();
        let (lx, ly) = physical_to_logical(phys_x, phys_y, sf);

        // Update top-28pt hover state (pill smoothly fades in ONLY when hovering top zone).
        let new_hover = if self.input.dragging_device.is_none() {
            self.layouts
                .iter()
                .find(|l| l.hover_zone.contains(lx, ly) && l.contains_rounded_bezel(lx, ly))
                .map(|l| l.device_id.clone())
        } else {
            None
        };
        if new_hover != self.input.hovered_top_device {
            if let Some(ref id) = new_hover {
                self.input.pill_render_device = Some(id.clone());
            }
            self.input.hovered_top_device = new_hover;
            self.pill_last_tick = Instant::now();
            self.request_redraw_if_visible();
        }

        self.sync_cursor_at_logical(lx, ly);

        if let Some(dev_id) = &self.input.dragging_device
            && let Some(tile) = self.layouts.iter().find(|l| l.device_id == *dev_id)
        {
            let (dx, dy) = map_logical_to_device(tile, lx, ly);
            let moved_enough = self
                .input
                .last_sent_move
                .is_none_or(|(px, py)| (px - dx).abs() + (py - dy).abs() >= 2);
            if moved_enough {
                self.input.last_sent_move = Some((dx, dy));
                let _ = self
                    .client
                    .send_input(dev_id, HumanInputEvent::PointerMove { x: dx, y: dy });
            }
        }
    }

    fn handle_mouse_wheel(&mut self, delta: MouseScrollDelta, phase: TouchPhase) {
        if self.input.dragging_device.is_some() {
            return;
        }
        let (_, _, sf) = self.logical_viewport();
        let (lx, ly) = physical_to_logical(self.cursor_phys.0, self.cursor_phys.1, sf);
        let (dx, dy) = match delta {
            MouseScrollDelta::PixelDelta(pos) => ((pos.x / sf) as f32, (pos.y / sf) as f32),
            MouseScrollDelta::LineDelta(x, y) => (x * 24.0, y * 24.0),
        };

        let Some((sx, sy)) = self.input.trackpad.on_scroll(dx, dy, phase, Instant::now()) else {
            return;
        };

        // Route two-finger swipe to the hovered phone tile (or focused tile as fallback).
        let target_tile = self
            .layouts
            .iter()
            .find(|l| l.contains_rounded_bezel(lx, ly))
            .or_else(|| {
                self.input
                    .focused_device
                    .as_deref()
                    .and_then(|id| self.layouts.iter().find(|l| l.device_id == id))
            });
        let Some(tile) = target_tile else {
            return;
        };
        let device_id = tile.device_id.clone();
        self.input.focused_device = Some(device_id.clone());
        let (x1, y1, x2, y2) = compute_trackpad_swipe_points(tile, lx, ly, sx, sy);
        let _ = self
            .client
            .send_input(&device_id, HumanInputEvent::PointerDown { x: x1, y: y1 });
        let _ = self
            .client
            .send_input(&device_id, HumanInputEvent::PointerUp { x: x2, y: y2 });
    }

    fn handle_key(&mut self, event_loop: &ActiveEventLoop, event: &KeyEvent) {
        if event.state != ElementState::Pressed {
            return;
        }
        let mods = self.input.modifiers.state();
        let primary_mod = mods.super_key() || mods.control_key();

        if primary_mod
            && let Key::Character(ref ch) = event.logical_key
            && matches!(ch.to_ascii_lowercase().as_str(), "w" | "q")
        {
            self.ensure_cleanup();
            event_loop.exit();
            return;
        }

        if matches!(event.logical_key, Key::Named(NamedKey::Tab)) && !self.tiles.is_empty() {
            let idx = self
                .input
                .focused_device
                .as_deref()
                .and_then(|id| self.tiles.iter().position(|t| t.descriptor.id == id))
                .map(|i| (i + 1) % self.tiles.len())
                .unwrap_or(0);
            self.input.focused_device = Some(self.tiles[idx].descriptor.id.clone());
            self.request_redraw_if_visible();
            return;
        }

        let Some(target) = self.input.focused_device.clone() else {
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
            info!(closed_sessions = closed, "cleaned up mgo sessions");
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

        // Truly frameless transparent borderless floating window: zero outer rectangular
        // window border, zero permanent traffic lights, natural rounded silhouette shadow.
        #[allow(unused_mut)]
        let mut attrs = WindowAttributes::default()
            .with_title(self.title.clone())
            .with_inner_size(LogicalSize::new(init_w as f64, init_h as f64))
            .with_min_inner_size(LogicalSize::new(240.0_f64, 420.0_f64))
            .with_decorations(false)
            .with_transparent(true)
            .with_resizable(false);

        #[cfg(target_os = "macos")]
        {
            attrs = attrs.with_has_shadow(true);
        }
        #[cfg(target_os = "linux")]
        {
            attrs = attrs.with_name(APP_DISPLAY_NAME, APP_DISPLAY_NAME);
        }
        #[cfg(target_os = "windows")]
        {
            attrs = attrs.with_class_name(APP_DISPLAY_NAME);
        }

        self.cursors = Some(MirrorCursors::build(event_loop));

        match event_loop.create_window(attrs) {
            Ok(win) => {
                let win = Arc::new(win);
                match GpuRenderer::new(Arc::clone(&win)) {
                    Ok(renderer) => {
                        info!(adapter = %renderer.adapter_name(), "mgo frameless transparent window ready");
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
                self.input.modifiers = mods;
            }
            WindowEvent::Focused(false) => {
                let (_, _, sf) = self.logical_viewport();
                let (pointer_up, had_hover) =
                    self.input
                        .on_focus_lost(&self.layouts, self.cursor_phys, sf);
                if let Some((dev_id, ev)) = pointer_up {
                    let _ = self.client.send_input(&dev_id, ev);
                }
                if let (Some(win), Some(cursors)) = (&self.window, &self.cursors) {
                    win.set_cursor(cursors.cursor_for(CursorState::Outside));
                }
                if had_hover {
                    self.pill_last_tick = Instant::now();
                    self.request_redraw_if_visible();
                }
            }
            WindowEvent::CursorMoved { position, .. } => {
                self.handle_pointer_move(position.x, position.y);
            }
            WindowEvent::CursorLeft { .. } => {
                self.input.trackpad.reset();
                self.apply_cursor_state(CursorState::Outside);
                if self.input.hovered_top_device.take().is_some() {
                    self.pill_last_tick = Instant::now();
                    self.request_redraw_if_visible();
                }
            }
            WindowEvent::MouseInput {
                state,
                button: MouseButton::Left,
                ..
            } => {
                self.handle_pointer_button(event_loop, state);
            }
            WindowEvent::MouseWheel { delta, phase, .. } => {
                self.handle_mouse_wheel(delta, phase);
            }
            WindowEvent::KeyboardInput { event, .. } => {
                self.handle_key(event_loop, &event);
            }
            WindowEvent::RedrawRequested => {
                if let Some(win) = &self.window {
                    let sz = win.inner_size();
                    if should_skip_redraw(sz.width, sz.height) {
                        return;
                    }
                }
                self.refresh_layout();

                // Advance smooth top-pill fade-in / fade-out animation.
                let now = Instant::now();
                let dt = now.duration_since(self.pill_last_tick).as_secs_f32();
                self.pill_last_tick = now;
                let target_visible = self.input.hovered_top_device.is_some();
                self.input.pill_opacity =
                    step_pill_opacity(self.input.pill_opacity, target_visible, dt);
                if self.input.pill_opacity <= 0.001 && !target_visible {
                    self.input.pill_render_device = None;
                }
                let pill_animating = (target_visible && self.input.pill_opacity < 0.999)
                    || (!target_visible && self.input.pill_opacity > 0.001);

                let (vw, vh, _) = self.logical_viewport();
                let connected = self.client.daemon_connected();
                let focused = self.input.focused_device.as_deref();
                let hovered = self.input.pill_render_device.as_deref();
                let pill_opacity = self.input.pill_opacity;
                if let Some(renderer) = &mut self.renderer {
                    match renderer.render(
                        vw,
                        vh,
                        &self.tiles,
                        &self.layouts,
                        focused,
                        hovered,
                        pill_opacity,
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

                if pill_animating {
                    self.request_redraw_if_visible();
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
    use super::{
        APP_DISPLAY_NAME, InteractionState, TrackpadSwipeState, compute_trackpad_swipe_points,
        resolve_window_title, should_skip_redraw, step_pill_opacity,
    };
    use crate::cursor::CursorState;
    use crate::layout::{TileSpec, compute_grid_layout};
    use mgo_core::HumanInputEvent;
    use std::time::{Duration, Instant};
    use winit::event::TouchPhase;

    #[test]
    fn window_title_defaults_strictly_to_mgo() {
        assert_eq!(APP_DISPLAY_NAME, "mgo");
        assert_eq!(resolve_window_title(""), "mgo");
        assert_eq!(resolve_window_title("   "), "mgo");
        assert_eq!(resolve_window_title("mgo"), "mgo");
    }

    #[test]
    fn skips_redraw_when_minimized_zero_size() {
        assert!(should_skip_redraw(0, 0));
        assert!(should_skip_redraw(0, 760));
        assert!(should_skip_redraw(1120, 0));
        assert!(!should_skip_redraw(1120, 760));
    }

    #[test]
    fn pill_opacity_smoothly_fades_in_and_out() {
        let mid = step_pill_opacity(0.0, true, 0.07);
        assert!(
            mid > 0.3 && mid < 0.7,
            "expected partial fade-in, got {mid}"
        );
        assert_eq!(step_pill_opacity(mid, true, 0.20), 1.0);

        let fade_out = step_pill_opacity(1.0, false, 0.08);
        assert!(
            fade_out > 0.3 && fade_out < 0.7,
            "expected partial fade-out, got {fade_out}"
        );
        assert_eq!(step_pill_opacity(fade_out, false, 0.25), 0.0);
    }

    #[test]
    fn trackpad_two_finger_flick_debounces_to_single_crisp_swipe() {
        let mut tp = TrackpadSwipeState::default();
        let t0 = Instant::now();

        assert!(tp.on_scroll(-10.0, 1.0, TouchPhase::Started, t0).is_none());
        let fired = tp
            .on_scroll(
                -20.0,
                2.0,
                TouchPhase::Moved,
                t0 + Duration::from_millis(12),
            )
            .expect("should trigger on threshold");
        assert!(fired.0 < -25.0);

        // Trailing momentum within the same gesture must NOT double-trigger.
        assert!(
            tp.on_scroll(
                -35.0,
                0.0,
                TouchPhase::Moved,
                t0 + Duration::from_millis(24)
            )
            .is_none()
        );
        assert!(
            tp.on_scroll(0.0, 0.0, TouchPhase::Ended, t0 + Duration::from_millis(40))
                .is_none()
        );

        // A fresh gesture after the 400ms momentum-tail cooldown fires cleanly.
        let t1 = t0 + Duration::from_millis(450);
        let fired2 = tp
            .on_scroll(32.0, 0.0, TouchPhase::Started, t1)
            .expect("fresh gesture after cooldown should trigger");
        assert!(fired2.0 > 25.0);
    }

    #[test]
    fn trackpad_swipe_points_align_with_horizontal_and_vertical_axes() {
        let specs = vec![TileSpec {
            device_id: "ios:1".to_string(),
            device_width: 1170,
            device_height: 2532,
            is_desktop: false,
        }];
        let layouts = compute_grid_layout(346.0, 720.0, &specs);
        let tile = &layouts[0];
        let cx = tile.screen_rect.x + tile.screen_rect.w * 0.5;
        let cy = tile.screen_rect.y + tile.screen_rect.h * 0.5;

        let (x1, y1, x2, y2) = compute_trackpad_swipe_points(tile, cx, cy, -40.0, 4.0);
        assert!(x1 > x2, "left flick should swipe right-to-left");
        assert_eq!(y1, y2);

        let (vx1, vy1, vx2, vy2) = compute_trackpad_swipe_points(tile, cx, cy, 3.0, -40.0);
        assert_eq!(vx1, vx2);
        assert!(vy1 > vy2, "down scroll should drag bottom-to-top");
    }

    #[test]
    fn trackpad_cancelled_gesture_resets_accumulators_and_never_fires_swipe() {
        let mut tp = TrackpadSwipeState::default();
        let t0 = Instant::now();

        // Accumulate above TRACKPAD_END_MIN_PT (12pt) but below trigger threshold (26pt).
        assert!(tp.on_scroll(-18.0, 0.0, TouchPhase::Started, t0).is_none());
        // Cancelled must return None (NOT fire a swipe like Ended would) and clear accumulators.
        assert!(
            tp.on_scroll(
                0.0,
                0.0,
                TouchPhase::Cancelled,
                t0 + Duration::from_millis(10)
            )
            .is_none()
        );
        // Subsequent tiny Ended after cancellation must also not fire using stale deltas.
        assert!(
            tp.on_scroll(0.0, 0.0, TouchPhase::Ended, t0 + Duration::from_millis(20))
                .is_none()
        );
    }

    #[test]
    fn focus_loss_finalizes_active_drag_and_clears_transient_input_state() {
        let specs = vec![TileSpec {
            device_id: "ios:1".to_string(),
            device_width: 1170,
            device_height: 2532,
            is_desktop: false,
        }];
        let layouts = compute_grid_layout(346.0, 720.0, &specs);
        let tile = &layouts[0];
        let cx_phys = (tile.screen_rect.x + tile.screen_rect.w * 0.5) as f64 * 2.0;
        let cy_phys = (tile.screen_rect.y + tile.screen_rect.h * 0.5) as f64 * 2.0;

        let mut st = InteractionState {
            cursor_state: CursorState::TouchPressed,
            focused_device: Some("ios:1".to_string()),
            hovered_top_device: Some("ios:1".to_string()),
            pill_render_device: Some("ios:1".to_string()),
            pill_opacity: 1.0,
            dragging_device: Some("ios:1".to_string()),
            last_sent_move: Some((500, 1200)),
            ..Default::default()
        };
        let t0 = Instant::now();
        assert!(
            st.trackpad
                .on_scroll(-18.0, 0.0, TouchPhase::Started, t0)
                .is_none()
        );

        let (pointer_up, had_hover) = st.on_focus_lost(&layouts, (cx_phys, cy_phys), 2.0);
        assert!(had_hover);
        let (dev_id, ev) = pointer_up.expect("active drag must emit PointerUp on focus loss");
        assert_eq!(dev_id, "ios:1");
        assert!(matches!(ev, HumanInputEvent::PointerUp { .. }));
        assert!(st.dragging_device.is_none());
        assert!(st.last_sent_move.is_none());
        assert!(st.hovered_top_device.is_none());
        assert_eq!(st.cursor_state, CursorState::Outside);
        // Trackpad accumulators were reset so a follow-up Ended does not fire a stale swipe.
        assert!(
            st.trackpad
                .on_scroll(0.0, 0.0, TouchPhase::Ended, t0 + Duration::from_millis(10))
                .is_none()
        );
    }

    #[test]
    fn device_disconnect_clears_active_drag_hover_pill_and_trackpad_state() {
        let mut st = InteractionState {
            cursor_state: CursorState::TouchPressed,
            focused_device: Some("ios:gone".to_string()),
            hovered_top_device: Some("ios:gone".to_string()),
            pill_render_device: Some("ios:gone".to_string()),
            pill_opacity: 0.9,
            dragging_device: Some("ios:gone".to_string()),
            last_sent_move: Some((420, 900)),
            ..Default::default()
        };
        let t0 = Instant::now();
        assert!(
            st.trackpad
                .on_scroll(-16.0, 0.0, TouchPhase::Started, t0)
                .is_none()
        );

        let invalidated = st.prune_disconnected(&["ios:other"]);
        assert!(invalidated);
        assert_eq!(st.focused_device.as_deref(), Some("ios:other"));
        assert!(st.dragging_device.is_none());
        assert!(st.last_sent_move.is_none());
        assert!(st.hovered_top_device.is_none());
        assert!(st.pill_render_device.is_none());
        assert_eq!(st.pill_opacity, 0.0);
        assert!(
            st.trackpad
                .on_scroll(0.0, 0.0, TouchPhase::Ended, t0 + Duration::from_millis(10))
                .is_none()
        );
    }
}
