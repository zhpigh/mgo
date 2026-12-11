//! Native `winit` frameless transparent desktop window & input event loop.
//!
//! Renders an authentic Apple macOS iPhone Mirroring-style floating rounded phone window
//! with true alpha=0 transparent exterior, invisible outer hover-chrome gutter (`36pt` top
//! header + `8pt` left/right/bottom margins), smooth animated dark charcoal outer shell and
//! external macOS traffic lights (`160ms` ease-out cubic reveal, `180ms` ease-in-out hide),
//! ZERO in-screen floating top pill, native-Retina GPU analytical SDF touch-point cursor with
//! leak-free OS cursor hiding, macOS trackpad two-finger swipe gestures, HiDPI-accurate 0ms human
//! preemption pointer/drag/key forwarding, keyboard shortcuts (`Cmd/Ctrl+W/Q` close,
//! `Cmd/Ctrl+T` takeover, `Cmd/Ctrl+R` release, `Cmd/Ctrl+H` home, `Escape` back, `Tab` cycle
//! focus), and clean daemon teardown on exit.

use crate::client::{
    DEFAULT_APPROVAL_POLL_INTERVAL, DaemonClientHandle, TileSnapshot, is_pending_approval_active,
};
use crate::clipboard::read_host_clipboard_text_async;
use crate::cursor::{
    CursorState, ResolvedCursorTarget, SdfTouchCursor, TouchCursorStyle,
    resolve_cursor_target_with_context, sanitize_scale_factor,
};
use crate::layout::{
    ApprovalPillAction, HeaderAction, OuterChromeLayout, TileLayout, TileSpec,
    compute_ideal_window_size, compute_window_layout, hit_test_physical, map_logical_to_device,
    monitor_work_area_bounds, physical_to_logical,
};
use crate::renderer::{ActiveSdfCursor, GpuRenderer, OuterChromeRenderState};
use mgo_core::{ControlOwner, HumanInputEvent, now_ms};
use std::sync::Arc;
use std::time::Instant;
use tokio::time::Duration;
use tracing::{error, info, warn};
use uuid::Uuid;
use winit::application::ApplicationHandler;
use winit::dpi::LogicalSize;
use winit::event::{
    ElementState, KeyEvent, Modifiers, MouseButton, MouseScrollDelta, TouchPhase, WindowEvent,
};
use winit::event_loop::{ActiveEventLoop, EventLoop};
use winit::keyboard::{Key, ModifiersState, NamedKey};
#[cfg(target_os = "macos")]
use winit::platform::macos::WindowAttributesExtMacOS;
#[cfg(target_os = "windows")]
use winit::platform::windows::WindowAttributesExtWindows;
#[cfg(target_os = "linux")]
use winit::platform::x11::WindowAttributesExtX11;
use winit::window::{Cursor, CursorIcon, Window, WindowAttributes, WindowId};

/// Canonical lowercase product & window display name across all platforms.
pub const APP_DISPLAY_NAME: &str = "mgo";

/// Smooth reveal duration for the external macOS outer hover chrome shell (160ms ease-out cubic).
pub const HOVER_CHROME_REVEAL_SECS: f32 = 0.160;
/// Smooth hide duration for the external macOS outer hover chrome shell (180ms ease-in-out cubic).
pub const HOVER_CHROME_HIDE_SECS: f32 = 0.180;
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
    pub verbose_telemetry: bool,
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

/// Rescales cached physical cursor coordinates proportionally when `ScaleFactorChanged` fires
/// so logical coordinates and `[0..1]` device hit-testing remain pixel-accurate before the next
/// `CursorMoved` event arrives.
pub fn rescale_cursor_physical(
    cursor_phys: (f64, f64),
    old_scale_factor: f64,
    new_scale_factor: f64,
) -> (f64, f64) {
    let old_sf = sanitize_scale_factor(old_scale_factor);
    let new_sf = sanitize_scale_factor(new_scale_factor);
    let ratio = new_sf / old_sf;
    (cursor_phys.0 * ratio, cursor_phys.1 * ratio)
}

/// Pure, deterministic keyboard action resolved from a `winit` `KeyboardInput` event + modifiers.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum KeyDispatchAction {
    None,
    CloseWindow,
    CycleFocus,
    Takeover,
    Release,
    ApprovePending,
    DismissPending,
    PasteClipboard,
    SendKey(&'static str),
    SendText(String),
}

/// Translates a `winit` keyboard event into a deterministic [`KeyDispatchAction`].
///
/// - Ignores key-up (`ElementState::Released`).
/// - Handles desktop shortcuts (`Cmd` on macOS / `Ctrl` on Linux & Windows):
///   `W`/`Q` (close), `V` (host clipboard paste), `H` (Home), `T` (takeover), `R` (release),
///   `Enter` (approve focused tile's pending high-risk action), `Tab` (cycle focus across multi-device grid).
/// - Suppresses printable text whenever `Cmd`/`Ctrl`/`Alt` shortcut modifiers are held.
/// - Maps special navigation/editing keys (`Enter`, `Backspace`, `Escape` -> `Back`, `Tab`,
///   `ArrowUp`, `ArrowDown`, `ArrowLeft`, `ArrowRight`, `Delete`, `Home`) to WS `KeyPress`.
/// - Forwards printable UTF-8 text (filtering control chars & macOS PUA function keys) to WS `Text`.
pub fn resolve_key_action(
    logical_key: &Key,
    text: Option<&str>,
    mods: ModifiersState,
    state: ElementState,
) -> KeyDispatchAction {
    if state != ElementState::Pressed {
        return KeyDispatchAction::None;
    }

    let shortcut_mod = (mods.super_key() || mods.control_key()) && !mods.alt_key();
    let any_shortcut_mod = mods.super_key() || mods.control_key() || mods.alt_key();

    if shortcut_mod {
        match logical_key {
            Key::Character(ch) => match ch.to_ascii_lowercase().as_str() {
                "w" | "q" => return KeyDispatchAction::CloseWindow,
                "v" => return KeyDispatchAction::PasteClipboard,
                "h" => return KeyDispatchAction::SendKey("Home"),
                "t" => return KeyDispatchAction::Takeover,
                "r" => return KeyDispatchAction::Release,
                _ => return KeyDispatchAction::None,
            },
            Key::Named(NamedKey::Enter) => return KeyDispatchAction::ApprovePending,
            Key::Named(NamedKey::Tab) => return KeyDispatchAction::CycleFocus,
            _ => return KeyDispatchAction::None,
        }
    }

    if any_shortcut_mod {
        return KeyDispatchAction::None;
    }

    match logical_key {
        Key::Named(NamedKey::Enter) => return KeyDispatchAction::SendKey("Enter"),
        Key::Named(NamedKey::Backspace) => return KeyDispatchAction::SendKey("Backspace"),
        Key::Named(NamedKey::Escape) => return KeyDispatchAction::SendKey("Back"),
        Key::Named(NamedKey::Tab) => return KeyDispatchAction::SendKey("Tab"),
        Key::Named(NamedKey::ArrowUp) => return KeyDispatchAction::SendKey("ArrowUp"),
        Key::Named(NamedKey::ArrowDown) => return KeyDispatchAction::SendKey("ArrowDown"),
        Key::Named(NamedKey::ArrowLeft) => return KeyDispatchAction::SendKey("ArrowLeft"),
        Key::Named(NamedKey::ArrowRight) => return KeyDispatchAction::SendKey("ArrowRight"),
        Key::Named(NamedKey::Delete) => return KeyDispatchAction::SendKey("Delete"),
        Key::Named(NamedKey::Home) => return KeyDispatchAction::SendKey("Home"),
        _ => {}
    }

    let raw_text: Option<&str> = match text {
        Some(t) => Some(t),
        None => match logical_key {
            Key::Named(NamedKey::Space) => Some(" "),
            Key::Character(s) => Some(s.as_str()),
            _ => None,
        },
    };

    if let Some(raw) = raw_text {
        let clean: String = raw
            .chars()
            .filter(|&c| !c.is_control() && !('\u{F700}'..='\u{F8FF}').contains(&c))
            .collect();
        if !clean.is_empty() {
            return KeyDispatchAction::SendText(clean);
        }
    }

    KeyDispatchAction::None
}

/// Context-aware key resolver accounting for whether the focused tile currently has an active
/// pending high-risk approval:
/// - `Cmd/Ctrl+Enter` resolves to `ApprovePending` ONLY when an approval is pending (otherwise `None`).
/// - Unmodified `Esc` resolves to `DismissPending` when an approval is pending (otherwise `SendKey("Back")`).
pub fn resolve_key_action_with_approval(
    logical_key: &Key,
    text: Option<&str>,
    mods: ModifiersState,
    state: ElementState,
    has_pending_approval: bool,
) -> KeyDispatchAction {
    if state == ElementState::Pressed
        && has_pending_approval
        && !mods.super_key()
        && !mods.control_key()
        && !mods.alt_key()
        && matches!(logical_key, Key::Named(NamedKey::Escape))
    {
        return KeyDispatchAction::DismissPending;
    }
    let action = resolve_key_action(logical_key, text, mods, state);
    if matches!(action, KeyDispatchAction::ApprovePending) && !has_pending_approval {
        return KeyDispatchAction::None;
    }
    action
}

/// Outcome of hit-testing a click against any active on-demand bottom approval pill.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ApprovalClickOutcome {
    Approve {
        device_id: String,
        approval_id: Uuid,
    },
    Dismiss {
        device_id: String,
        approval_id: Uuid,
    },
    /// Click landed on the approval pill capsule outside the two buttons: consume so it NEVER
    /// leaks a touch tap through to the underlying phone screen.
    Consumed { device_id: String },
}

/// Hit-tests `(lx, ly)` against all tiles that currently have an active (unexpired) pending approval.
/// Returns `Some(...)` whenever the click must be handled/consumed by the approval pill and MUST
/// NOT leak through as a phone screen tap.
pub fn route_approval_pill_click(
    tiles: &[TileSnapshot],
    layouts: &[TileLayout],
    lx: f32,
    ly: f32,
    now: u64,
) -> Option<ApprovalClickOutcome> {
    for (tile, layout) in tiles.iter().zip(layouts.iter()) {
        let Some(pending) = tile
            .pending_approval
            .as_ref()
            .filter(|p| is_pending_approval_active(p, now))
        else {
            continue;
        };
        if let Some(action) = layout.hit_test_approval_pill(lx, ly) {
            return Some(match action {
                ApprovalPillAction::Approve => ApprovalClickOutcome::Approve {
                    device_id: tile.descriptor.id.clone(),
                    approval_id: pending.pending_id,
                },
                ApprovalPillAction::Dismiss => ApprovalClickOutcome::Dismiss {
                    device_id: tile.descriptor.id.clone(),
                    approval_id: pending.pending_id,
                },
                ApprovalPillAction::ConsumeOnly => ApprovalClickOutcome::Consumed {
                    device_id: tile.descriptor.id.clone(),
                },
            });
        }
    }
    None
}

/// Pure deterministic outcome of a left-button press across the outer header, approval pill,
/// live phone screen, metallic bezel rim, and transparent exterior.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PointerPressOutcome {
    CloseWindow,
    MinimizeWindow,
    DisabledZoom,
    CloseTile(String),
    DragWindow,
    Approval(ApprovalClickOutcome),
    PhoneTouch {
        device_id: String,
        device_x: i32,
        device_y: i32,
    },
    Ignore,
}

/// Routes a left-button press cleanly with strict priority:
/// 1. External top outer header (`header_rect` — strictly above all phone bezels, ZERO screen overlap)
/// 2. On-demand bottom high-risk approval pill (only when an active unexpired approval exists)
/// 3. Live phone screen (`screen_rect`, including the very top status-bar pixel `y == screen_rect.y`)
/// 4. Metallic bezel rim or revealed outer shell margin -> smooth window drag
/// 5. Idle transparent exterior -> ignore
pub fn route_pointer_press(
    tiles: &[TileSnapshot],
    layouts: &[TileLayout],
    chrome: &OuterChromeLayout,
    hover_chrome_alpha: f32,
    cursor_phys: (f64, f64),
    scale_factor: f64,
    now: u64,
) -> PointerPressOutcome {
    let (lx, ly) = physical_to_logical(cursor_phys.0, cursor_phys.1, scale_factor);

    // 1. Strictly external top outer header (traffic lights, per-tile close dots, drag handle).
    if let Some(action) = chrome.hit_test_header(lx, ly) {
        return match action {
            HeaderAction::CloseWindow => PointerPressOutcome::CloseWindow,
            HeaderAction::MinimizeWindow => PointerPressOutcome::MinimizeWindow,
            HeaderAction::DisabledZoom => PointerPressOutcome::DisabledZoom,
            HeaderAction::CloseTile(id) => PointerPressOutcome::CloseTile(id),
            HeaderAction::DragWindow => PointerPressOutcome::DragWindow,
        };
    }

    // 2. On-demand bottom high-risk approval pill strictly before phone screen hit-testing.
    if let Some(outcome) = route_approval_pill_click(tiles, layouts, lx, ly, now) {
        return PointerPressOutcome::Approval(outcome);
    }

    // 3. Inside live phone display -> ALWAYS dispatch phone touch (never closes/minimizes/drags!).
    if let Some(hit) = hit_test_physical(layouts, cursor_phys.0, cursor_phys.1, scale_factor) {
        let in_rounded_screen = layouts
            .iter()
            .find(|l| l.device_id == hit.device_id)
            .is_some_and(|l| l.contains_rounded_screen(lx, ly));
        if hit.in_screen && in_rounded_screen {
            return PointerPressOutcome::PhoneTouch {
                device_id: hit.device_id,
                device_x: hit.device_x,
                device_y: hit.device_y,
            };
        }
        return PointerPressOutcome::DragWindow;
    }

    // 4. Revealed outer shell margin around the phone(s) -> drag window cleanly.
    if hover_chrome_alpha > 0.05 && chrome.contains_rounded_shell(lx, ly) {
        return PointerPressOutcome::DragWindow;
    }

    PointerPressOutcome::Ignore
}

/// Ease-out cubic curve (`0.0 -> 1.0`) for crisp macOS outer hover shell reveal.
pub fn ease_out_cubic(t: f32) -> f32 {
    let x = 1.0 - t.clamp(0.0, 1.0);
    1.0 - x * x * x
}

/// Ease-in-out cubic curve (`0.0 -> 1.0`) for smooth macOS outer hover shell hide.
pub fn ease_in_out_cubic(t: f32) -> f32 {
    let x = t.clamp(0.0, 1.0);
    if x < 0.5 {
        4.0 * x * x * x
    } else {
        1.0 - (-2.0 * x + 2.0).powi(3) * 0.5
    }
}

/// Timestamp-driven smooth opacity state machine for the external macOS outer hover chrome shell.
///
/// - Reveal: `160ms` ease-out cubic (`0.0 -> 1.0`)
/// - Hide: `180ms` ease-in-out cubic (`1.0 -> 0.0`)
/// - Reversal-safe mid-flight with proportional remaining duration (zero visual pop)
/// - Stops requesting redraws immediately once settled at `0.0` or `1.0` (0% idle CPU/GPU)
#[derive(Debug, Clone)]
pub struct HoverChromeAnimation {
    target_revealed: bool,
    start_alpha: f32,
    current_alpha: f32,
    progress: f32,
    last_tick: Instant,
}

impl HoverChromeAnimation {
    pub fn new(now: Instant) -> Self {
        Self {
            target_revealed: false,
            start_alpha: 0.0,
            current_alpha: 0.0,
            progress: 1.0,
            last_tick: now,
        }
    }

    pub fn alpha(&self) -> f32 {
        self.current_alpha
    }

    pub fn target_revealed(&self) -> bool {
        self.target_revealed
    }

    /// Returns `true` iff the animation has not yet settled at its target (`0.0` or `1.0`).
    pub fn is_animating(&self) -> bool {
        let target = if self.target_revealed { 1.0 } else { 0.0 };
        self.progress < 1.0 && (self.current_alpha - target).abs() > 1e-4
    }

    /// Updates the desired reveal target (`true` = revealed, `false` = hidden).
    /// Returns `true` if the target changed and a redraw should be scheduled.
    pub fn set_target(&mut self, revealed: bool, now: Instant) -> bool {
        if self.target_revealed == revealed {
            return false;
        }
        let _ = self.advance(now);
        self.target_revealed = revealed;
        self.start_alpha = self.current_alpha;
        let target = if revealed { 1.0 } else { 0.0 };
        if (self.start_alpha - target).abs() <= 1e-4 {
            self.current_alpha = target;
            self.progress = 1.0;
            self.last_tick = now;
            return false;
        }
        self.progress = 0.0;
        self.last_tick = now;
        true
    }

    /// Advances the animation to `now`, returning `(current_alpha, still_animating)`.
    /// Once settled at `0.0` or `1.0`, `still_animating` is strictly `false` (zero idle redraws!).
    pub fn advance(&mut self, now: Instant) -> (f32, bool) {
        let target = if self.target_revealed { 1.0 } else { 0.0 };
        if !self.is_animating() {
            self.current_alpha = target;
            self.progress = 1.0;
            self.last_tick = now;
            return (target, false);
        }

        let dt = now
            .saturating_duration_since(self.last_tick)
            .as_secs_f32()
            .clamp(0.0, 1.0);
        self.last_tick = now;

        let base_duration = if self.target_revealed {
            HOVER_CHROME_REVEAL_SECS
        } else {
            HOVER_CHROME_HIDE_SECS
        };
        let span = (target - self.start_alpha).abs().max(0.05);
        let duration = (base_duration * span).max(0.01);

        self.progress = (self.progress + dt / duration).clamp(0.0, 1.0);
        if self.target_revealed {
            let eased = ease_out_cubic(self.progress);
            self.current_alpha =
                (self.start_alpha + (1.0 - self.start_alpha) * eased).clamp(0.0, 1.0);
        } else {
            let eased = ease_in_out_cubic(self.progress);
            self.current_alpha = (self.start_alpha * (1.0 - eased)).clamp(0.0, 1.0);
        }

        if self.progress >= 1.0 || (self.current_alpha - target).abs() <= 1e-4 {
            self.current_alpha = target;
            self.progress = 1.0;
            (target, false)
        } else {
            (self.current_alpha, true)
        }
    }

    /// Immediately resets the outer hover chrome to fully hidden (`alpha == 0.0`, settled).
    pub fn reset_hidden(&mut self, now: Instant) {
        self.target_revealed = false;
        self.start_alpha = 0.0;
        self.current_alpha = 0.0;
        self.progress = 1.0;
        self.last_tick = now;
    }
}

impl Default for HoverChromeAnimation {
    fn default() -> Self {
        Self::new(Instant::now())
    }
}

/// Returns `(device_id, pending_id)` for the currently focused tile iff it has an active
/// (unexpired) pending high-risk approval at `now`.
pub fn active_pending_approval_for_focused(
    tiles: &[TileSnapshot],
    focused_device: Option<&str>,
    now: u64,
) -> Option<(String, Uuid)> {
    let target = focused_device?;
    let tile = tiles.iter().find(|t| t.descriptor.id == target)?;
    let pending = tile
        .pending_approval
        .as_ref()
        .filter(|p| is_pending_approval_active(p, now))?;
    Some((tile.descriptor.id.clone(), pending.pending_id))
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

/// Side-effect commands emitted by [`InteractionState`] when OS cursor visibility,
/// OS cursor icon, or GPU SDF touch-circle rendering state changes.
///
/// Guarantees `set_os_cursor_visible` is ONLY emitted on actual state transitions
/// (never double-hiding or leaking hide counts) and `request_redraw` fires immediately
/// whenever the GPU SDF touch circle moves, appears, disappears, or changes mode.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct CursorSyncEffects {
    pub set_os_cursor_visible: Option<bool>,
    pub set_os_cursor_icon: Option<CursorIcon>,
    pub request_redraw: bool,
}

/// Pure UI interaction state extracted so focus-loss, cursor-leave, OS cursor visibility,
/// approval-bar visibility, and device-disconnect cleanup can be exhaustively verified in
/// unit tests without a display server.
struct InteractionState {
    window_focused: bool,
    cursor_state: CursorState,
    cursor_inside_window: bool,
    os_cursor_visible: bool,
    os_cursor_icon: CursorIcon,
    sdf_cursor_device: Option<String>,
    sdf_cursor_style: Option<TouchCursorStyle>,
    last_sdf_cursor_phys: Option<(f64, f64)>,
    focused_device: Option<String>,
    hover_chrome: HoverChromeAnimation,
    hovering_traffic_lights: bool,
    hovered_tile_close_idx: Option<usize>,
    dragging_device: Option<String>,
    last_sent_move: Option<(i32, i32)>,
    active_approval_devices: Vec<String>,
    busy_devices: Vec<String>,
    trackpad: TrackpadSwipeState,
    modifiers: Modifiers,
}

impl Default for InteractionState {
    fn default() -> Self {
        Self {
            window_focused: false,
            cursor_state: CursorState::Outside,
            cursor_inside_window: false,
            os_cursor_visible: true,
            os_cursor_icon: CursorIcon::Default,
            sdf_cursor_device: None,
            sdf_cursor_style: None,
            last_sdf_cursor_phys: None,
            focused_device: None,
            hover_chrome: HoverChromeAnimation::default(),
            hovering_traffic_lights: false,
            hovered_tile_close_idx: None,
            dragging_device: None,
            last_sent_move: None,
            active_approval_devices: Vec::new(),
            busy_devices: Vec::new(),
            trackpad: TrackpadSwipeState::default(),
            modifiers: Modifiers::default(),
        }
    }
}

impl InteractionState {
    /// Returns the active GPU SDF touch-point cursor to render ONLY when the window is focused,
    /// the pointer is inside an active phone tile video viewport, and the OS cursor is hidden.
    fn active_sdf_cursor(
        &self,
        cursor_phys: (f64, f64),
        scale_factor: f64,
    ) -> Option<ActiveSdfCursor<'_>> {
        if !self.window_focused || !self.cursor_inside_window || self.os_cursor_visible {
            return None;
        }
        let device_id = self.sdf_cursor_device.as_deref()?;
        let style = self.sdf_cursor_style?;
        Some(ActiveSdfCursor {
            device_id,
            cursor: SdfTouchCursor::from_physical(cursor_phys, scale_factor, style),
        })
    }

    /// Transitions OS cursor visibility, OS cursor icon, and GPU SDF touch-circle state
    /// strictly on real state changes (never emitting redundant `set_cursor_visible` calls).
    fn apply_resolved_cursor(
        &mut self,
        target: ResolvedCursorTarget,
        cursor_phys: (f64, f64),
    ) -> CursorSyncEffects {
        let mut effects = CursorSyncEffects::default();

        // Fail closed: GPU SDF touch cursor (and OS cursor hiding) is ONLY allowed when the window
        // is focused AND the pointer is inside an active phone video viewport.
        let allow_sdf = self.window_focused && self.cursor_inside_window;
        let active_touch = if allow_sdf {
            target.touch_device_id.zip(target.state.touch_style())
        } else {
            None
        };

        let effective_state = if active_touch.is_some() {
            target.state
        } else if target.state.uses_gpu_sdf() {
            CursorState::Outside
        } else {
            target.state
        };
        self.cursor_state = effective_state;

        if let Some((dev_id, style)) = active_touch {
            if self.os_cursor_visible {
                self.os_cursor_visible = false;
                effects.set_os_cursor_visible = Some(false);
            }
            let moved = self.last_sdf_cursor_phys.is_none_or(|(px, py)| {
                (px - cursor_phys.0).abs() > 1e-4 || (py - cursor_phys.1).abs() > 1e-4
            });
            let changed = self.sdf_cursor_style != Some(style)
                || self.sdf_cursor_device.as_deref() != Some(dev_id.as_str())
                || moved;
            self.sdf_cursor_device = Some(dev_id);
            self.sdf_cursor_style = Some(style);
            self.last_sdf_cursor_phys = Some(cursor_phys);
            if changed {
                effects.request_redraw = true;
            }
        } else {
            let next_icon = effective_state.os_cursor_icon();
            if !self.os_cursor_visible || next_icon != self.os_cursor_icon {
                self.os_cursor_icon = next_icon;
                effects.set_os_cursor_icon = Some(next_icon);
            }
            if !self.os_cursor_visible {
                self.os_cursor_visible = true;
                effects.set_os_cursor_visible = Some(true);
            }
            if self.sdf_cursor_style.is_some() || self.sdf_cursor_device.is_some() {
                self.sdf_cursor_device = None;
                self.sdf_cursor_style = None;
                self.last_sdf_cursor_phys = None;
                effects.request_redraw = true;
            }
        }

        effects
    }

    /// Recomputes cursor presentation against current `layouts`, `chrome`, and cached approval/busy device sets.
    fn sync_cursor_for_current_state(
        &mut self,
        layouts: &[TileLayout],
        chrome: Option<&OuterChromeLayout>,
        cursor_phys: (f64, f64),
        scale_factor: f64,
    ) -> CursorSyncEffects {
        if !self.window_focused || !self.cursor_inside_window || layouts.is_empty() {
            return self.apply_resolved_cursor(
                ResolvedCursorTarget::os(CursorState::Outside),
                cursor_phys,
            );
        }
        let (lx, ly) = physical_to_logical(cursor_phys.0, cursor_phys.1, scale_factor);
        let approval_refs: Vec<&str> = self
            .active_approval_devices
            .iter()
            .map(String::as_str)
            .collect();
        let busy_refs: Vec<&str> = self.busy_devices.iter().map(String::as_str).collect();
        let target = resolve_cursor_target_with_context(
            layouts,
            chrome,
            self.dragging_device.as_deref(),
            &approval_refs,
            &busy_refs,
            lx,
            ly,
        );
        self.apply_resolved_cursor(target, cursor_phys)
    }

    /// Marks window focused and immediately resyncs cursor presentation if the pointer is inside.
    fn on_focus_gained(
        &mut self,
        layouts: &[TileLayout],
        chrome: Option<&OuterChromeLayout>,
        cursor_phys: (f64, f64),
        scale_factor: f64,
    ) -> CursorSyncEffects {
        self.window_focused = true;
        self.sync_cursor_for_current_state(layouts, chrome, cursor_phys, scale_factor)
    }

    /// Finalizes any active drag, smoothly collapses outer hover chrome, clears transient
    /// modifier/trackpad state on focus loss, and immediately restores `os_cursor_visible = true`
    /// and `CursorIcon::Default`.
    ///
    /// Returns `(pointer_up, needs_chrome_redraw, cursor_effects)`.
    fn on_focus_lost(
        &mut self,
        layouts: &[TileLayout],
        cursor_phys: (f64, f64),
        scale_factor: f64,
        now: Instant,
    ) -> (Option<(String, HumanInputEvent)>, bool, CursorSyncEffects) {
        let pointer_up = self.dragging_device.take().and_then(|dev_id| {
            let tile = layouts.iter().find(|l| l.device_id == dev_id)?;
            let (lx, ly) = physical_to_logical(cursor_phys.0, cursor_phys.1, scale_factor);
            let (dx, dy) = map_logical_to_device(tile, lx, ly);
            Some((dev_id, HumanInputEvent::PointerUp { x: dx, y: dy }))
        });
        self.last_sent_move = None;
        let had_hover = self.hover_chrome.set_target(false, now)
            || self.hover_chrome.alpha() > 0.001
            || self.hovering_traffic_lights
            || self.hovered_tile_close_idx.is_some();
        self.hovering_traffic_lights = false;
        self.hovered_tile_close_idx = None;
        self.modifiers = Modifiers::default();
        self.trackpad.reset();
        self.window_focused = false;
        self.cursor_inside_window = false;
        let effects =
            self.apply_resolved_cursor(ResolvedCursorTarget::os(CursorState::Outside), cursor_phys);
        (pointer_up, had_hover, effects)
    }

    /// Smoothly collapses outer hover chrome, immediately restores `os_cursor_visible = true` +
    /// `CursorIcon::Default`, and hides the GPU SDF touch circle when the pointer leaves the window.
    fn on_cursor_left(
        &mut self,
        cursor_phys: (f64, f64),
        now: Instant,
    ) -> (bool, CursorSyncEffects) {
        self.cursor_inside_window = false;
        self.trackpad.reset();
        let had_hover = self.hover_chrome.set_target(false, now)
            || self.hover_chrome.alpha() > 0.001
            || self.hovering_traffic_lights
            || self.hovered_tile_close_idx.is_some();
        self.hovering_traffic_lights = false;
        self.hovered_tile_close_idx = None;
        let effects =
            self.apply_resolved_cursor(ResolvedCursorTarget::os(CursorState::Outside), cursor_phys);
        (had_hover, effects)
    }

    /// Immediately restores `os_cursor_visible = true` + `CursorIcon::Default` on window close
    /// or application shutdown.
    fn on_shutdown(&mut self, cursor_phys: (f64, f64)) -> CursorSyncEffects {
        self.window_focused = false;
        self.cursor_inside_window = false;
        self.dragging_device = None;
        self.last_sent_move = None;
        self.hover_chrome.reset_hidden(Instant::now());
        self.hovering_traffic_lights = false;
        self.hovered_tile_close_idx = None;
        self.trackpad.reset();
        self.apply_resolved_cursor(ResolvedCursorTarget::os(CursorState::Outside), cursor_phys)
    }

    /// Synchronizes external outer hover chrome reveal target, traffic-light hover glyphs, and
    /// multi-device per-tile close button hover against `chrome` and `(cursor_phys, scale_factor)`.
    ///
    /// Returns `true` iff visual hover-chrome state changed and a redraw should be scheduled.
    fn sync_hover_chrome(
        &mut self,
        chrome: Option<&OuterChromeLayout>,
        cursor_phys: (f64, f64),
        scale_factor: f64,
        now: Instant,
    ) -> bool {
        let active_pointer = self.cursor_inside_window && self.dragging_device.is_none();
        let (wants_reveal, hover_tl, hover_tile_close) =
            if active_pointer && let Some(outer) = chrome {
                let (lx, ly) = physical_to_logical(cursor_phys.0, cursor_phys.1, scale_factor);
                (
                    outer.is_in_reveal_trigger(lx, ly),
                    outer.is_hovering_traffic_lights(lx, ly),
                    outer.hovered_tile_close_index(lx, ly),
                )
            } else {
                (false, false, None)
            };

        let chrome_target_changed = self.hover_chrome.set_target(wants_reveal, now);
        let hover_glyph_changed = hover_tl != self.hovering_traffic_lights
            || hover_tile_close != self.hovered_tile_close_idx;
        self.hovering_traffic_lights = hover_tl;
        self.hovered_tile_close_idx = hover_tile_close;

        chrome_target_changed
            || (hover_glyph_changed && (wants_reveal || self.hover_chrome.alpha() > 0.001))
    }

    /// Atomically prunes disconnected devices, updates active approval/AI-busy device sets,
    /// preserves/recomputes multi-device per-tile close button hover against current `chrome`,
    /// and resynchronizes OS cursor visibility & GPU SDF cursor state in a single pass.
    ///
    /// Fixes the simultaneous disconnect + approval/owner change race so a removed device and a
    /// concurrent approval/owner flip on another tile can never drop a cursor transition.
    fn sync_tiles_and_cursor(
        &mut self,
        tiles: &[TileSnapshot],
        layouts: &[TileLayout],
        chrome: Option<&OuterChromeLayout>,
        cursor_phys: (f64, f64),
        scale_factor: f64,
        now: u64,
    ) -> CursorSyncEffects {
        let prev_tile_close = self.hovered_tile_close_idx;
        let live_ids: Vec<&str> = tiles.iter().map(|t| t.descriptor.id.as_str()).collect();
        let _disconnected = self.prune_disconnected(&live_ids);

        self.active_approval_devices = tiles
            .iter()
            .filter(|t| {
                t.pending_approval
                    .as_ref()
                    .is_some_and(|p| is_pending_approval_active(p, now))
            })
            .map(|t| t.descriptor.id.clone())
            .collect();
        self.busy_devices = tiles
            .iter()
            .filter(|t| matches!(t.owner, ControlOwner::Ai { .. }))
            .map(|t| t.descriptor.id.clone())
            .collect();

        let next_tile_close = if self.cursor_inside_window
            && self.dragging_device.is_none()
            && let Some(outer) = chrome
        {
            let (lx, ly) = physical_to_logical(cursor_phys.0, cursor_phys.1, scale_factor);
            outer.hovered_tile_close_index(lx, ly)
        } else {
            None
        };
        let tile_close_changed = next_tile_close != prev_tile_close;
        self.hovered_tile_close_idx = next_tile_close;

        let mut effects = if tiles.is_empty() {
            self.apply_resolved_cursor(ResolvedCursorTarget::os(CursorState::Outside), cursor_phys)
        } else {
            self.sync_cursor_for_current_state(layouts, chrome, cursor_phys, scale_factor)
        };
        if tile_close_changed
            && (self.hover_chrome.target_revealed() || self.hover_chrome.alpha() > 0.001)
        {
            effects.request_redraw = true;
        }
        effects
    }

    /// Prunes references to disconnected devices from focus, drag, SDF cursor,
    /// approval, and trackpad state.
    /// Returns `true` if a removed device invalidated active interaction state.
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

        if let Some(ref sdf_dev) = self.sdf_cursor_device
            && !live_ids.contains(&sdf_dev.as_str())
        {
            invalidated = true;
        }

        if invalidated || live_ids.len() < 2 {
            self.hovered_tile_close_idx = None;
        }

        let prev_approvals = self.active_approval_devices.len();
        self.active_approval_devices
            .retain(|id| live_ids.contains(&id.as_str()));
        if self.active_approval_devices.len() != prev_approvals {
            invalidated = true;
        }

        let prev_busy = self.busy_devices.len();
        self.busy_devices
            .retain(|id| live_ids.contains(&id.as_str()));
        if self.busy_devices.len() != prev_busy {
            invalidated = true;
        }

        if live_ids.is_empty() && (!self.os_cursor_visible || self.sdf_cursor_style.is_some()) {
            invalidated = true;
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

pub fn run_native_window(rt: tokio::runtime::Handle, cfg: DesktopAppConfig) -> Result<(), String> {
    let event_loop = EventLoop::<UserWakeEvent>::with_user_event()
        .build()
        .map_err(|e| format!("failed to create winit event loop: {e}"))?;
    let proxy = event_loop.create_proxy();

    let wake = Arc::new(move || {
        let _ = proxy.send_event(UserWakeEvent::Redraw);
    });
    let client = DaemonClientHandle::spawn_with_telemetry_options(
        &rt,
        cfg.daemon_url.clone(),
        Duration::from_millis(cfg.poll_interval_ms.max(200)),
        DEFAULT_APPROVAL_POLL_INTERVAL,
        cfg.include_local_desktop,
        cfg.verbose_telemetry,
        wake,
    );

    let initial_layout = compute_window_layout(346.0, 720.0, &[]);
    let mut app = MirrorApp {
        rt,
        client,
        title: resolve_window_title(&cfg.window_title),
        window: None,
        renderer: None,
        tiles: Vec::new(),
        layouts: initial_layout.tiles,
        chrome: initial_layout.chrome,
        input: InteractionState::default(),
        cursor_phys: (0.0, 0.0),
        scale_factor: 1.0,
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
    chrome: OuterChromeLayout,
    input: InteractionState,
    cursor_phys: (f64, f64),
    scale_factor: f64,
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

    fn apply_os_cursor_effects(&self, effects: CursorSyncEffects) {
        if let Some(win) = &self.window {
            // Apply icon BEFORE revealing cursor so macOS/X11/Wayland never flash a stale icon.
            if let Some(icon) = effects.set_os_cursor_icon {
                win.set_cursor(Cursor::Icon(icon));
            }
            if let Some(visible) = effects.set_os_cursor_visible {
                win.set_cursor_visible(visible);
            }
        }
    }

    fn apply_cursor_effects(&self, effects: CursorSyncEffects) {
        self.apply_os_cursor_effects(effects);
        if effects.request_redraw {
            self.request_redraw_if_visible();
        }
    }

    fn sync_cursor_current(&mut self) {
        let (_, _, sf) = self.logical_viewport();
        let now = now_ms();
        let effects = self.input.sync_tiles_and_cursor(
            &self.tiles,
            &self.layouts,
            Some(&self.chrome),
            self.cursor_phys,
            sf,
            now,
        );
        self.apply_cursor_effects(effects);
    }

    fn logical_viewport(&self) -> (f32, f32, f64) {
        let sf = sanitize_scale_factor(self.scale_factor);
        let Some(win) = &self.window else {
            return (346.0, 720.0, sf);
        };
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

    fn clear_local_pending_approval(&mut self, device_id: &str, approval_id: Uuid, now: u64) {
        if let Some(tile) = self.tiles.iter_mut().find(|t| t.descriptor.id == device_id)
            && tile
                .pending_approval
                .as_ref()
                .is_some_and(|p| p.pending_id == approval_id)
        {
            tile.pending_approval = None;
        }
        let (_, _, sf) = self.logical_viewport();
        let effects = self.input.sync_tiles_and_cursor(
            &self.tiles,
            &self.layouts,
            Some(&self.chrome),
            self.cursor_phys,
            sf,
            now,
        );
        self.apply_cursor_effects(effects);
    }

    fn refresh_layout(&mut self) {
        let now = now_ms();
        let _ = self.client.prune_expired_approvals(now);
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
            if let Some(win) = &self.window
                && let Some(new_sz) =
                    win.request_inner_size(LogicalSize::new(ideal_w as f64, ideal_h as f64))
                && !should_skip_redraw(new_sz.width, new_sz.height)
                && let Some(renderer) = &mut self.renderer
            {
                renderer.resize(new_sz.width, new_sz.height);
            }
        }

        let (vw, vh, sf) = self.logical_viewport();
        let wl = compute_window_layout(vw, vh, &specs);
        self.layouts = wl.tiles;
        self.chrome = wl.chrome;

        // Atomically prune disconnected tiles and resync approval/owner/OS-cursor/SDF state.
        // We apply OS cursor transitions immediately; callers either render on this exact tick
        // (`RedrawRequested`) or schedule a redraw right after (`resumed`).
        let effects = self.input.sync_tiles_and_cursor(
            &self.tiles,
            &self.layouts,
            Some(&self.chrome),
            self.cursor_phys,
            sf,
            now,
        );
        self.apply_os_cursor_effects(effects);
    }

    fn handle_pointer_button(&mut self, event_loop: &ActiveEventLoop, state: ElementState) {
        if !self.input.window_focused && self.window.as_ref().is_some_and(|w| w.has_focus()) {
            self.input.window_focused = true;
        }
        let (_, _, sf) = self.logical_viewport();
        let (lx, ly) = physical_to_logical(self.cursor_phys.0, self.cursor_phys.1, sf);

        match state {
            ElementState::Pressed => {
                let now = now_ms();
                let outcome = route_pointer_press(
                    &self.tiles,
                    &self.layouts,
                    &self.chrome,
                    self.input.hover_chrome.alpha(),
                    self.cursor_phys,
                    sf,
                    now,
                );
                match outcome {
                    PointerPressOutcome::CloseWindow => {
                        self.ensure_cleanup();
                        event_loop.exit();
                    }
                    PointerPressOutcome::MinimizeWindow => {
                        self.input.hover_chrome.reset_hidden(Instant::now());
                        self.input.hovering_traffic_lights = false;
                        self.input.hovered_tile_close_idx = None;
                        if let Some(win) = &self.window {
                            win.set_minimized(true);
                        }
                        self.request_redraw_if_visible();
                    }
                    PointerPressOutcome::DisabledZoom | PointerPressOutcome::Ignore => {}
                    PointerPressOutcome::CloseTile(dev_id) => {
                        self.client.dismiss_device(&dev_id);
                        self.tiles.retain(|t| t.descriptor.id != dev_id);
                        let (vw, vh, sf) = self.logical_viewport();
                        let specs = Self::build_specs(&self.tiles);
                        let wl = compute_window_layout(vw, vh, &specs);
                        self.layouts = wl.tiles;
                        self.chrome = wl.chrome;
                        let _ = self.input.sync_hover_chrome(
                            Some(&self.chrome),
                            self.cursor_phys,
                            sf,
                            Instant::now(),
                        );
                        self.sync_cursor_current();
                        self.request_redraw_if_visible();
                    }
                    PointerPressOutcome::DragWindow => {
                        if let Some(win) = &self.window {
                            let _ = win.drag_window();
                        }
                    }
                    PointerPressOutcome::Approval(approval_outcome) => {
                        match approval_outcome {
                            ApprovalClickOutcome::Approve {
                                device_id,
                                approval_id,
                            } => {
                                self.input.focused_device = Some(device_id.clone());
                                self.client.approve_pending(&device_id, approval_id);
                                self.clear_local_pending_approval(&device_id, approval_id, now);
                            }
                            ApprovalClickOutcome::Dismiss {
                                device_id,
                                approval_id,
                            } => {
                                self.input.focused_device = Some(device_id.clone());
                                self.client.dismiss_pending(&device_id, approval_id);
                                self.clear_local_pending_approval(&device_id, approval_id, now);
                            }
                            ApprovalClickOutcome::Consumed { device_id } => {
                                self.input.focused_device = Some(device_id);
                            }
                        }
                        self.request_redraw_if_visible();
                    }
                    PointerPressOutcome::PhoneTouch {
                        device_id,
                        device_x,
                        device_y,
                    } => {
                        self.input.focused_device = Some(device_id.clone());
                        self.input.dragging_device = Some(device_id.clone());
                        self.input.last_sent_move = Some((device_x, device_y));
                        self.sync_cursor_current();
                        let _ = self.client.send_input(
                            &device_id,
                            HumanInputEvent::PointerDown {
                                x: device_x,
                                y: device_y,
                            },
                        );
                        self.request_redraw_if_visible();
                    }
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
                self.sync_cursor_current();
            }
        }
    }

    fn handle_pointer_move(&mut self, phys_x: f64, phys_y: f64) {
        self.cursor_phys = (phys_x, phys_y);
        self.input.cursor_inside_window = true;
        if !self.input.window_focused && self.window.as_ref().is_some_and(|w| w.has_focus()) {
            self.input.window_focused = true;
        }
        let (_, _, sf) = self.logical_viewport();
        let (lx, ly) = physical_to_logical(phys_x, phys_y, sf);

        // Reveal the external macOS outer hover chrome shell strictly when hovering the 36pt
        // top outer header or the subtle <=5pt top bezel trigger lip (never during phone drag).
        if self
            .input
            .sync_hover_chrome(Some(&self.chrome), self.cursor_phys, sf, Instant::now())
        {
            self.request_redraw_if_visible();
        }

        self.sync_cursor_current();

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
        let now = now_ms();
        let focused_pending = active_pending_approval_for_focused(
            &self.tiles,
            self.input.focused_device.as_deref(),
            now,
        );
        let action = resolve_key_action_with_approval(
            &event.logical_key,
            event.text.as_deref(),
            self.input.modifiers.state(),
            event.state,
            focused_pending.is_some(),
        );

        match action {
            KeyDispatchAction::None => {}
            KeyDispatchAction::CloseWindow => {
                self.ensure_cleanup();
                event_loop.exit();
            }
            KeyDispatchAction::CycleFocus => {
                if !self.tiles.is_empty() {
                    let idx = self
                        .input
                        .focused_device
                        .as_deref()
                        .and_then(|id| self.tiles.iter().position(|t| t.descriptor.id == id))
                        .map(|i| (i + 1) % self.tiles.len())
                        .unwrap_or(0);
                    self.input.focused_device = Some(self.tiles[idx].descriptor.id.clone());
                    self.request_redraw_if_visible();
                }
            }
            KeyDispatchAction::Takeover => {
                if let Some(target) = self.input.focused_device.clone() {
                    self.client.takeover(&target, "desktop_shortcut_takeover");
                    self.request_redraw_if_visible();
                }
            }
            KeyDispatchAction::Release => {
                if let Some(target) = self.input.focused_device.clone() {
                    self.client.release(&target);
                    self.request_redraw_if_visible();
                }
            }
            KeyDispatchAction::ApprovePending => {
                if let Some((target, approval_id)) = focused_pending {
                    self.client.approve_pending(&target, approval_id);
                    self.clear_local_pending_approval(&target, approval_id, now);
                    self.request_redraw_if_visible();
                }
            }
            KeyDispatchAction::DismissPending => {
                if let Some((target, approval_id)) = focused_pending {
                    self.client.dismiss_pending(&target, approval_id);
                    self.clear_local_pending_approval(&target, approval_id, now);
                    self.request_redraw_if_visible();
                }
            }
            KeyDispatchAction::PasteClipboard => {
                if let Some(target) = self.input.focused_device.clone() {
                    let client = self.client.clone();
                    self.rt.spawn(async move {
                        if let Some(text) = read_host_clipboard_text_async().await {
                            let _ = client.send_text(&target, text);
                        }
                    });
                }
            }
            KeyDispatchAction::SendKey(key) => {
                if let Some(target) = self.input.focused_device.clone() {
                    let _ = self.client.send_input(
                        &target,
                        HumanInputEvent::KeyPress {
                            key: key.to_string(),
                        },
                    );
                }
            }
            KeyDispatchAction::SendText(text) => {
                if let Some(target) = self.input.focused_device.clone() {
                    let _ = self.client.send_text(&target, text);
                }
            }
        }
    }

    fn ensure_cleanup(&mut self) {
        // Always restore OS cursor visibility + default arrow before exiting/closing.
        let effects = self.input.on_shutdown(self.cursor_phys);
        self.apply_os_cursor_effects(effects);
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

        match event_loop.create_window(attrs) {
            Ok(win) => {
                let win = Arc::new(win);
                self.scale_factor = sanitize_scale_factor(win.scale_factor());
                self.input.window_focused = win.has_focus();
                match GpuRenderer::new(Arc::clone(&win)) {
                    Ok(renderer) => {
                        info!(
                            adapter = %renderer.adapter_name(),
                            scale_factor = self.scale_factor,
                            "mgo frameless transparent window ready"
                        );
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
                    let sf = sanitize_scale_factor(self.scale_factor);
                    let vw = (new_size.width as f64 / sf) as f32;
                    let vh = (new_size.height as f64 / sf) as f32;
                    let specs = Self::build_specs(&self.tiles);
                    let wl = compute_window_layout(vw, vh, &specs);
                    self.layouts = wl.tiles;
                    self.chrome = wl.chrome;
                    if self.input.cursor_inside_window {
                        let _ = self.input.sync_hover_chrome(
                            Some(&self.chrome),
                            self.cursor_phys,
                            sf,
                            Instant::now(),
                        );
                    }
                    self.sync_cursor_current();
                    if let Some(w) = &self.window {
                        w.request_redraw();
                    }
                }
            }
            WindowEvent::ScaleFactorChanged { scale_factor, .. } => {
                let old_sf = self.scale_factor;
                let new_sf = sanitize_scale_factor(scale_factor);
                self.scale_factor = new_sf;
                self.cursor_phys = rescale_cursor_physical(self.cursor_phys, old_sf, new_sf);

                // Keep multi-device grid bounded inside the new monitor's work area.
                let (vw, vh, _) = self.logical_viewport();
                let (mon_w, mon_h) = self.monitor_logical_size();
                let (max_w, max_h) = monitor_work_area_bounds(mon_w, mon_h);
                if vw > max_w + 1.0 || vh > max_h + 1.0 {
                    let specs = Self::build_specs(&self.tiles);
                    let (ideal_w, ideal_h) = compute_ideal_window_size(&specs, mon_w, mon_h);
                    if let Some(win) = &self.window
                        && let Some(new_sz) =
                            win.request_inner_size(LogicalSize::new(ideal_w as f64, ideal_h as f64))
                        && !should_skip_redraw(new_sz.width, new_sz.height)
                        && let Some(renderer) = &mut self.renderer
                    {
                        renderer.resize(new_sz.width, new_sz.height);
                    }
                }

                let (vw, vh, sf) = self.logical_viewport();
                let specs = Self::build_specs(&self.tiles);
                let wl = compute_window_layout(vw, vh, &specs);
                self.layouts = wl.tiles;
                self.chrome = wl.chrome;
                if self.input.cursor_inside_window {
                    let _ = self.input.sync_hover_chrome(
                        Some(&self.chrome),
                        self.cursor_phys,
                        sf,
                        Instant::now(),
                    );
                }
                self.sync_cursor_current();
                self.request_redraw_if_visible();
            }
            WindowEvent::ModifiersChanged(mods) => {
                self.input.modifiers = mods;
            }
            WindowEvent::Focused(true) => {
                let (_, _, sf) = self.logical_viewport();
                let effects = self.input.on_focus_gained(
                    &self.layouts,
                    Some(&self.chrome),
                    self.cursor_phys,
                    sf,
                );
                self.apply_cursor_effects(effects);
            }
            WindowEvent::Focused(false) => {
                let (_, _, sf) = self.logical_viewport();
                let (pointer_up, needs_chrome_redraw, effects) =
                    self.input
                        .on_focus_lost(&self.layouts, self.cursor_phys, sf, Instant::now());
                if let Some((dev_id, ev)) = pointer_up {
                    let _ = self.client.send_input(&dev_id, ev);
                }
                self.apply_cursor_effects(effects);
                if needs_chrome_redraw {
                    self.request_redraw_if_visible();
                }
            }
            WindowEvent::CursorMoved { position, .. } => {
                self.handle_pointer_move(position.x, position.y);
            }
            WindowEvent::CursorLeft { .. } => {
                let (needs_chrome_redraw, effects) =
                    self.input.on_cursor_left(self.cursor_phys, Instant::now());
                self.apply_cursor_effects(effects);
                if needs_chrome_redraw {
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

                // Advance smooth outer hover chrome animation (160ms ease-out cubic reveal,
                // 180ms ease-in-out hide) and stop requesting redraws once settled at 0.0 or 1.0!
                let (chrome_alpha, chrome_animating) =
                    self.input.hover_chrome.advance(Instant::now());

                let (vw, vh, sf) = self.logical_viewport();
                let connected = self.client.daemon_connected();
                let focused = self.input.focused_device.as_deref();
                let sdf_cursor = self.input.active_sdf_cursor(self.cursor_phys, sf);
                let chrome_render = OuterChromeRenderState {
                    layout: &self.chrome,
                    alpha: chrome_alpha,
                    scale_factor: sf as f32,
                    hovering_traffic_lights: self.input.hovering_traffic_lights,
                    hovered_tile_close_idx: self.input.hovered_tile_close_idx,
                };
                if let Some(renderer) = &mut self.renderer {
                    match renderer.render(
                        vw,
                        vh,
                        &self.tiles,
                        &self.layouts,
                        focused,
                        chrome_render,
                        connected,
                        sdf_cursor,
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

                if chrome_animating {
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
        APP_DISPLAY_NAME, ApprovalClickOutcome, CursorSyncEffects, HOVER_CHROME_HIDE_SECS,
        HOVER_CHROME_REVEAL_SECS, HoverChromeAnimation, InteractionState, KeyDispatchAction,
        PointerPressOutcome, TrackpadSwipeState, active_pending_approval_for_focused,
        compute_trackpad_swipe_points, ease_in_out_cubic, ease_out_cubic, rescale_cursor_physical,
        resolve_key_action, resolve_key_action_with_approval, resolve_window_title,
        route_approval_pill_click, route_pointer_press, should_skip_redraw,
    };
    use crate::client::TileSnapshot;
    use crate::cursor::{CursorState, TouchCursorStyle, resolve_cursor_state_with_approvals};
    use crate::layout::{
        TileSpec, compute_grid_layout, compute_ideal_window_size, compute_window_layout,
        hit_test_physical,
    };
    use mgo_core::{
        ConnectionState, ControlOwner, DeviceCapabilities, DeviceDescriptor, HumanInputEvent,
        LatencyStats, PendingApproval, Platform, TargetKind,
    };
    use std::time::{Duration, Instant};
    use uuid::Uuid;
    use winit::event::{ElementState, TouchPhase};
    use winit::keyboard::{Key, ModifiersState, NamedKey};
    use winit::window::CursorIcon;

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
    fn hover_chrome_animation_eases_reveal_and_hide_reverses_smoothly_and_stops_idle_redraws() {
        let t0 = Instant::now();
        let mut anim = HoverChromeAnimation::new(t0);

        // Idle at rest: alpha == 0.0, zero animation / redraws requested.
        assert_eq!(anim.alpha(), 0.0);
        assert!(!anim.is_animating());
        assert_eq!(anim.advance(t0 + Duration::from_secs(5)), (0.0, false));
        assert!(!anim.set_target(false, t0 + Duration::from_secs(5)));

        // Reveal (160ms ease-out cubic: 0.0 -> 1.0): fast smooth start, clamps cleanly to 1.0,
        // and stops requesting redraws once settled!
        let r0 = t0 + Duration::from_secs(6);
        assert!(anim.set_target(true, r0));
        assert!(anim.is_animating());

        let (a_quarter, busy_q) = anim.advance(r0 + Duration::from_millis(40));
        assert!(busy_q);
        assert!(
            (a_quarter - ease_out_cubic(0.25)).abs() < 1e-3,
            "expected ease-out cubic at 25% (~0.578), got {a_quarter}"
        );

        let (a_half, busy_h) = anim.advance(r0 + Duration::from_millis(80));
        assert!(busy_h);
        assert!(a_half > a_quarter && (a_half - ease_out_cubic(0.50)).abs() < 1e-3);

        let (a_done, busy_done) =
            anim.advance(r0 + Duration::from_secs_f32(HOVER_CHROME_REVEAL_SECS));
        assert_eq!(a_done, 1.0);
        assert!(
            !busy_done,
            "must stop requesting redraws once settled at 1.0"
        );
        assert!(!anim.is_animating());
        // Repeated idle ticks at 1.0 stay settled with zero redraw loop.
        assert_eq!(anim.advance(r0 + Duration::from_secs(2)), (1.0, false));

        // Hide (180ms ease-in-out cubic: 1.0 -> 0.0): gentle ease-in, monotonic decrease, settles at 0.0.
        let h0 = r0 + Duration::from_secs(3);
        assert!(anim.set_target(false, h0));
        assert!(anim.is_animating());

        let (h_quarter, busy_hq) = anim.advance(h0 + Duration::from_millis(45));
        assert!(busy_hq);
        assert!(
            (h_quarter - (1.0 - ease_in_out_cubic(0.25))).abs() < 1e-3,
            "expected ease-in-out hide at 25% (~0.9375), got {h_quarter}"
        );

        let (h_half, busy_hh) = anim.advance(h0 + Duration::from_millis(90));
        assert!(busy_hh);
        assert!(h_half < h_quarter && (h_half - 0.5).abs() < 1e-3);

        let (h_done, busy_hdone) =
            anim.advance(h0 + Duration::from_secs_f32(HOVER_CHROME_HIDE_SECS));
        assert_eq!(h_done, 0.0);
        assert!(
            !busy_hdone,
            "must stop requesting redraws once settled at 0.0"
        );
        assert!(!anim.is_animating());

        // Mid-flight reversal: reveal to ~50%, immediately reverse to hide without any visual jump.
        let m0 = h0 + Duration::from_secs(1);
        assert!(anim.set_target(true, m0));
        let (mid_alpha, mid_busy) = anim.advance(m0 + Duration::from_millis(32));
        assert!(mid_busy && mid_alpha > 0.2 && mid_alpha < 0.8);
        assert!(anim.set_target(false, m0 + Duration::from_millis(32)));
        assert!((anim.alpha() - mid_alpha).abs() < 1e-4);
        let (rev_done, rev_busy) = anim.advance(m0 + Duration::from_millis(300));
        assert_eq!(rev_done, 0.0);
        assert!(!rev_busy);
    }

    #[test]
    fn pointer_press_routes_top_screen_pixel_to_phone_and_external_header_to_traffic_lights() {
        let now = 4_000_000u64;
        let specs = vec![
            TileSpec {
                device_id: "ios:phone-1".to_string(),
                device_width: 1170,
                device_height: 2532,
                is_desktop: false,
            },
            TileSpec {
                device_id: "android:phone-2".to_string(),
                device_width: 1080,
                device_height: 2400,
                is_desktop: false,
            },
        ];
        let tiles = vec![
            make_tile_snapshot("ios:phone-1", None),
            make_tile_snapshot("android:phone-2", None),
        ];
        let (vw, vh) = compute_ideal_window_size(&specs, 1440.0, 900.0);
        let wl = compute_window_layout(vw, vh, &specs);
        let layouts = &wl.tiles;
        let chrome = &wl.chrome;

        // 1. Clicking the VERY TOP PIXEL of EVERY phone screen (status bar / Dynamic Island /
        //    notification shade) ALWAYS dispatches PhoneTouch — BOTH when chrome is idle (0.0)
        //    AND when chrome is fully revealed (1.0), across 1x/2x/3x scale factors!
        for &alpha in &[0.0_f32, 1.0_f32] {
            for &scale in &[1.0_f64, 2.0_f64, 3.0_f64] {
                for tile in layouts {
                    let top_cx = tile.screen_rect.x + tile.screen_rect.w * 0.5;
                    let top_y = tile.screen_rect.y;
                    let outcome = route_pointer_press(
                        &tiles,
                        layouts,
                        chrome,
                        alpha,
                        (top_cx as f64 * scale, top_y as f64 * scale),
                        scale,
                        now,
                    );
                    assert!(
                        matches!(
                            outcome,
                            PointerPressOutcome::PhoneTouch { ref device_id, device_y: 0, .. }
                                if device_id == &tile.device_id
                        ),
                        "alpha={alpha} scale={scale}: top pixel of {} produced {outcome:?}",
                        tile.device_id
                    );
                }
            }
        }

        // 2. Clicking external macOS traffic lights in top outer header:
        //    Red -> CloseWindow, Yellow -> MinimizeWindow, Grey -> DisabledZoom, Header -> DragWindow.
        assert_eq!(
            route_pointer_press(
                &tiles,
                layouts,
                chrome,
                1.0,
                (
                    chrome.close_button.cx as f64 * 2.0,
                    chrome.close_button.cy as f64 * 2.0
                ),
                2.0,
                now
            ),
            PointerPressOutcome::CloseWindow
        );
        assert_eq!(
            route_pointer_press(
                &tiles,
                layouts,
                chrome,
                1.0,
                (
                    chrome.minimize_button.cx as f64 * 2.0,
                    chrome.minimize_button.cy as f64 * 2.0
                ),
                2.0,
                now
            ),
            PointerPressOutcome::MinimizeWindow
        );
        assert_eq!(
            route_pointer_press(
                &tiles,
                layouts,
                chrome,
                1.0,
                (
                    chrome.zoom_button.cx as f64 * 2.0,
                    chrome.zoom_button.cy as f64 * 2.0
                ),
                2.0,
                now
            ),
            PointerPressOutcome::DisabledZoom
        );
        let drag_x = chrome.zoom_button.cx + 42.0;
        let drag_y = chrome.header_rect.y + chrome.header_rect.h * 0.5;
        assert_eq!(
            route_pointer_press(
                &tiles,
                layouts,
                chrome,
                1.0,
                (drag_x as f64 * 2.0, drag_y as f64 * 2.0),
                2.0,
                now
            ),
            PointerPressOutcome::DragWindow
        );

        // 3. Clicking multi-device per-tile close dot strictly in the external top header -> CloseTile.
        assert_eq!(chrome.tile_close_buttons.len(), 2);
        let tc1 = &chrome.tile_close_buttons[1];
        assert_eq!(
            route_pointer_press(
                &tiles,
                layouts,
                chrome,
                1.0,
                (tc1.button.cx as f64 * 2.0, tc1.button.cy as f64 * 2.0),
                2.0,
                now
            ),
            PointerPressOutcome::CloseTile("android:phone-2".to_string())
        );

        // 4. Hovering top outer header / traffic lights restores OS arrow cursor (`os_cursor_visible = true`,
        //    `CursorIcon::Default`) and hides GPU SDF touch circle!
        let mut st = InteractionState {
            window_focused: true,
            cursor_inside_window: true,
            ..Default::default()
        };
        let screen_pt = (
            (layouts[0].screen_rect.x + layouts[0].screen_rect.w * 0.5) as f64 * 2.0,
            (layouts[0].screen_rect.y + 40.0) as f64 * 2.0,
        );
        let eff_in = st.sync_tiles_and_cursor(&tiles, layouts, Some(chrome), screen_pt, 2.0, now);
        assert!(!st.os_cursor_visible);
        assert_eq!(eff_in.set_os_cursor_visible, Some(false));
        assert!(st.active_sdf_cursor(screen_pt, 2.0).is_some());

        let header_pt = (drag_x as f64 * 2.0, drag_y as f64 * 2.0);
        let eff_hdr = st.sync_tiles_and_cursor(&tiles, layouts, Some(chrome), header_pt, 2.0, now);
        assert!(st.os_cursor_visible);
        assert_eq!(st.os_cursor_icon, CursorIcon::Default);
        assert_eq!(eff_hdr.set_os_cursor_visible, Some(true));
        assert!(st.active_sdf_cursor(header_pt, 2.0).is_none());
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

        let t0 = Instant::now();
        let mut hover_chrome = HoverChromeAnimation::new(t0);
        hover_chrome.set_target(true, t0);
        let _ = hover_chrome.advance(t0 + Duration::from_millis(200));

        let mut st = InteractionState {
            window_focused: true,
            cursor_inside_window: true,
            os_cursor_visible: false,
            cursor_state: CursorState::TouchPressed,
            sdf_cursor_device: Some("ios:1".to_string()),
            sdf_cursor_style: Some(TouchCursorStyle::Pressed),
            focused_device: Some("ios:1".to_string()),
            hover_chrome,
            hovering_traffic_lights: true,
            dragging_device: Some("ios:1".to_string()),
            last_sent_move: Some((500, 1200)),
            ..Default::default()
        };
        assert!(
            st.trackpad
                .on_scroll(-18.0, 0.0, TouchPhase::Started, t0)
                .is_none()
        );

        let (pointer_up, had_hover, effects) = st.on_focus_lost(
            &layouts,
            (cx_phys, cy_phys),
            2.0,
            t0 + Duration::from_millis(210),
        );
        assert!(had_hover);
        let (dev_id, ev) = pointer_up.expect("active drag must emit PointerUp on focus loss");
        assert_eq!(dev_id, "ios:1");
        assert!(matches!(ev, HumanInputEvent::PointerUp { .. }));
        assert!(st.dragging_device.is_none());
        assert!(st.last_sent_move.is_none());
        assert!(!st.hover_chrome.target_revealed());
        assert!(!st.hovering_traffic_lights);
        assert_eq!(st.cursor_state, CursorState::Outside);
        assert!(st.os_cursor_visible);
        assert_eq!(st.os_cursor_icon, CursorIcon::Default);
        assert!(st.active_sdf_cursor((cx_phys, cy_phys), 2.0).is_none());
        assert_eq!(effects.set_os_cursor_visible, Some(true));
        assert_eq!(effects.set_os_cursor_icon, Some(CursorIcon::Default));
        assert!(effects.request_redraw);
        // Trackpad accumulators were reset so a follow-up Ended does not fire a stale swipe.
        assert!(
            st.trackpad
                .on_scroll(0.0, 0.0, TouchPhase::Ended, t0 + Duration::from_millis(10))
                .is_none()
        );
    }

    #[test]
    fn device_disconnect_clears_active_drag_and_trackpad_state() {
        let mut st = InteractionState {
            cursor_state: CursorState::TouchPressed,
            focused_device: Some("ios:gone".to_string()),
            hovered_tile_close_idx: Some(1),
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
        assert!(st.hovered_tile_close_idx.is_none());
        assert!(
            st.trackpad
                .on_scroll(0.0, 0.0, TouchPhase::Ended, t0 + Duration::from_millis(10))
                .is_none()
        );
    }

    #[test]
    fn keyboard_mapping_covers_unicode_special_keys_shortcuts_and_modifier_suppression() {
        let none = ModifiersState::empty();
        let shift = ModifiersState::SHIFT;
        let cmd = ModifiersState::SUPER;
        let ctrl = ModifiersState::CONTROL;
        let alt = ModifiersState::ALT;

        // 1. Key-up events are ALWAYS ignored.
        assert_eq!(
            resolve_key_action(
                &Key::Character("a".into()),
                Some("a"),
                none,
                ElementState::Released
            ),
            KeyDispatchAction::None
        );

        // 2. Printable ASCII, shifted symbols, Space, and Unicode/CJK/Emoji forward as SendText.
        assert_eq!(
            resolve_key_action(
                &Key::Character("a".into()),
                Some("a"),
                none,
                ElementState::Pressed
            ),
            KeyDispatchAction::SendText("a".into())
        );
        assert_eq!(
            resolve_key_action(
                &Key::Character("A".into()),
                Some("A"),
                shift,
                ElementState::Pressed
            ),
            KeyDispatchAction::SendText("A".into())
        );
        assert_eq!(
            resolve_key_action(
                &Key::Character("你".into()),
                Some("你好🚀"),
                none,
                ElementState::Pressed
            ),
            KeyDispatchAction::SendText("你好🚀".into())
        );
        assert_eq!(
            resolve_key_action(
                &Key::Named(NamedKey::Space),
                Some(" "),
                none,
                ElementState::Pressed
            ),
            KeyDispatchAction::SendText(" ".into())
        );
        // Control characters & macOS PUA function codes are stripped cleanly.
        assert_eq!(
            resolve_key_action(
                &Key::Character("x".into()),
                Some("\x03\u{F700}"),
                none,
                ElementState::Pressed
            ),
            KeyDispatchAction::None
        );

        // 3. All 10 special keys map to canonical WS KeyPress names (even if OS supplies control text).
        let special = [
            (NamedKey::Enter, Some("\r"), "Enter"),
            (NamedKey::Backspace, Some("\x08"), "Backspace"),
            (NamedKey::Escape, Some("\x1b"), "Back"),
            (NamedKey::Tab, Some("\t"), "Tab"),
            (NamedKey::ArrowUp, None, "ArrowUp"),
            (NamedKey::ArrowDown, None, "ArrowDown"),
            (NamedKey::ArrowLeft, None, "ArrowLeft"),
            (NamedKey::ArrowRight, None, "ArrowRight"),
            (NamedKey::Delete, Some("\x7f"), "Delete"),
            (NamedKey::Home, None, "Home"),
        ];
        for (nk, txt, expected_key) in special {
            assert_eq!(
                resolve_key_action(&Key::Named(nk), txt, none, ElementState::Pressed),
                KeyDispatchAction::SendKey(expected_key),
                "special key {nk:?} mismatch"
            );
        }

        // 4. Shortcuts work with BOTH Cmd (macOS) and Ctrl (Linux/Windows).
        for m in [cmd, ctrl] {
            assert_eq!(
                resolve_key_action(
                    &Key::Character("v".into()),
                    Some("v"),
                    m,
                    ElementState::Pressed
                ),
                KeyDispatchAction::PasteClipboard
            );
            assert_eq!(
                resolve_key_action(
                    &Key::Character("V".into()),
                    Some("V"),
                    m | shift,
                    ElementState::Pressed
                ),
                KeyDispatchAction::PasteClipboard
            );
            assert_eq!(
                resolve_key_action(
                    &Key::Character("h".into()),
                    Some("h"),
                    m,
                    ElementState::Pressed
                ),
                KeyDispatchAction::SendKey("Home")
            );
            assert_eq!(
                resolve_key_action(
                    &Key::Character("t".into()),
                    Some("t"),
                    m,
                    ElementState::Pressed
                ),
                KeyDispatchAction::Takeover
            );
            assert_eq!(
                resolve_key_action(
                    &Key::Character("r".into()),
                    Some("r"),
                    m,
                    ElementState::Pressed
                ),
                KeyDispatchAction::Release
            );
            assert_eq!(
                resolve_key_action(
                    &Key::Character("w".into()),
                    Some("w"),
                    m,
                    ElementState::Pressed
                ),
                KeyDispatchAction::CloseWindow
            );
            assert_eq!(
                resolve_key_action(
                    &Key::Character("q".into()),
                    Some("q"),
                    m,
                    ElementState::Pressed
                ),
                KeyDispatchAction::CloseWindow
            );
            assert_eq!(
                resolve_key_action(&Key::Named(NamedKey::Tab), None, m, ElementState::Pressed),
                KeyDispatchAction::CycleFocus
            );
        }

        // 5. Unbound Cmd/Ctrl/Alt combinations suppress printable text cleanly.
        for m in [cmd, ctrl, alt, ctrl | alt, cmd | alt] {
            assert_eq!(
                resolve_key_action(
                    &Key::Character("a".into()),
                    Some("a"),
                    m,
                    ElementState::Pressed
                ),
                KeyDispatchAction::None
            );
        }
    }

    #[test]
    fn scale_factor_transition_preserves_pixel_accurate_hit_testing_across_1x_1_5x_2x() {
        let specs = vec![
            TileSpec {
                device_id: "phone-a".to_string(),
                device_width: 1170,
                device_height: 2532,
                is_desktop: false,
            },
            TileSpec {
                device_id: "phone-b".to_string(),
                device_width: 1080,
                device_height: 2400,
                is_desktop: false,
            },
        ];
        let layouts = compute_grid_layout(800.0, 720.0, &specs);
        let tile_b = &layouts[1];

        // Start hovering an arbitrary off-center point (0.35, 0.72) on phone-b at 1.0x.
        let lx = tile_b.screen_rect.x + tile_b.screen_rect.w * 0.35;
        let ly = tile_b.screen_rect.y + tile_b.screen_rect.h * 0.72;
        let mut cursor_phys = (lx as f64, ly as f64);
        let mut cur_sf = 1.0_f64;

        let baseline = hit_test_physical(&layouts, cursor_phys.0, cursor_phys.1, cur_sf)
            .expect("baseline 1x hit");
        assert_eq!(baseline.device_id, "phone-b");
        assert!(baseline.in_screen);

        // Simulate moving the window across 1.0x -> 1.5x -> 2.0x -> 1.0x monitors.
        for next_sf in [1.5_f64, 2.0, 1.5, 1.0] {
            cursor_phys = rescale_cursor_physical(cursor_phys, cur_sf, next_sf);
            cur_sf = next_sf;
            let hit = hit_test_physical(&layouts, cursor_phys.0, cursor_phys.1, cur_sf)
                .expect("post-dpi hit");
            assert_eq!(hit.device_id, baseline.device_id);
            assert_eq!(hit.in_screen, baseline.in_screen);
            assert!(
                (hit.device_x - baseline.device_x).abs() <= 1,
                "scale={next_sf}: device_x drifted {} vs {}",
                hit.device_x,
                baseline.device_x
            );
            assert!(
                (hit.device_y - baseline.device_y).abs() <= 1,
                "scale={next_sf}: device_y drifted {} vs {}",
                hit.device_y,
                baseline.device_y
            );
        }
    }

    #[test]
    fn focus_reassignment_on_multi_device_hotplug_disconnect_preserves_unfocused_and_updates_focused()
     {
        let mut st = InteractionState::default();

        // First device connects -> automatically focused.
        st.prune_disconnected(&["phone-1"]);
        assert_eq!(st.focused_device.as_deref(), Some("phone-1"));

        // More devices connect -> focus remains on phone-1 until user focuses phone-2.
        st.prune_disconnected(&["phone-1", "phone-2", "phone-3"]);
        assert_eq!(st.focused_device.as_deref(), Some("phone-1"));

        st.focused_device = Some("phone-2".to_string());
        // Disconnecting phone-3 does NOT steal focus from phone-2.
        st.prune_disconnected(&["phone-1", "phone-2"]);
        assert_eq!(st.focused_device.as_deref(), Some("phone-2"));

        // Disconnecting focused phone-2 cleanly reassigns focus to remaining phone-1.
        assert!(st.prune_disconnected(&["phone-1"]));
        assert_eq!(st.focused_device.as_deref(), Some("phone-1"));

        // All devices disconnect -> focused_device becomes None.
        assert!(st.prune_disconnected(&[]));
        assert!(st.focused_device.is_none());
    }

    fn make_tile_snapshot(id: &str, pending_approval: Option<PendingApproval>) -> TileSnapshot {
        TileSnapshot {
            descriptor: DeviceDescriptor {
                id: id.to_string(),
                name: id.to_string(),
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
    fn approval_pill_click_routes_approve_dismiss_and_never_leaks_tap_to_phone() {
        let now = 5_000_000u64;
        let approval_id = Uuid::new_v4();
        let pending = PendingApproval {
            pending_id: approval_id,
            session_id: Uuid::new_v4(),
            device_id: "ios:phone-1".to_string(),
            app_id: Some("com.example.wallet".to_string()),
            action_kind: "text".to_string(),
            payload_digest: "a".repeat(64),
            created_at_ms: now - 1_000,
            expires_at_ms: now + 30_000,
        };

        let tiles = vec![
            make_tile_snapshot("ios:phone-1", Some(pending.clone())),
            make_tile_snapshot("ios:phone-2", None),
        ];
        let specs = vec![
            TileSpec {
                device_id: "ios:phone-1".to_string(),
                device_width: 1170,
                device_height: 2532,
                is_desktop: false,
            },
            TileSpec {
                device_id: "ios:phone-2".to_string(),
                device_width: 1170,
                device_height: 2532,
                is_desktop: false,
            },
        ];
        let layouts = compute_grid_layout(800.0, 720.0, &specs);
        let tile1 = &layouts[0];
        let tile2 = &layouts[1];

        // 1. Clicking Approve green check on phone-1 routes to Approve (even though coordinates
        //    physically overlap `tile1.screen_rect`, the pill intercepts BEFORE phone tap!).
        let (ax, ay) = tile1.approval_approve_center();
        assert!(tile1.contains_rounded_screen(ax, ay));
        assert_eq!(
            route_approval_pill_click(&tiles, &layouts, ax, ay, now),
            Some(ApprovalClickOutcome::Approve {
                device_id: "ios:phone-1".to_string(),
                approval_id,
            })
        );
        assert_eq!(
            resolve_cursor_state_with_approvals(&layouts, None, None, &["ios:phone-1"], ax, ay),
            CursorState::ApprovalButton
        );

        // 2. Clicking Dismiss X on phone-1 routes to Dismiss without leaking to phone screen.
        let (dx, dy) = tile1.approval_dismiss_center();
        assert_eq!(
            route_approval_pill_click(&tiles, &layouts, dx, dy, now),
            Some(ApprovalClickOutcome::Dismiss {
                device_id: "ios:phone-1".to_string(),
                approval_id,
            })
        );
        assert_eq!(
            resolve_cursor_state_with_approvals(&layouts, None, None, &["ios:phone-1"], dx, dy),
            CursorState::ApprovalButton
        );

        // 3. Clicking the translucent pill body consumes the click without leaking a phone tap.
        let body_x = tile1.approval_pill_rect.x + tile1.approval_pill_rect.h * 0.5;
        let body_y = tile1.approval_pill_rect.y + tile1.approval_pill_rect.h * 0.5;
        assert_eq!(
            route_approval_pill_click(&tiles, &layouts, body_x, body_y, now),
            Some(ApprovalClickOutcome::Consumed {
                device_id: "ios:phone-1".to_string(),
            })
        );
        assert_eq!(
            resolve_cursor_state_with_approvals(
                &layouts,
                None,
                None,
                &["ios:phone-1"],
                body_x,
                body_y
            ),
            CursorState::Outside
        );

        // 4. Clicking phone-2 (NO pending approval) at its bottom region is NOT intercepted!
        let (ax2, ay2) = tile2.approval_approve_center();
        assert_eq!(
            route_approval_pill_click(&tiles, &layouts, ax2, ay2, now),
            None
        );

        // 5. Once TTL expires (`now >= expires_at_ms`), clicks pass through cleanly to phone-1.
        assert_eq!(
            route_approval_pill_click(&tiles, &layouts, ax, ay, pending.expires_at_ms),
            None
        );
    }

    #[test]
    fn approval_keyboard_shortcuts_route_to_focused_tile_and_respect_ttl() {
        let now = 9_000_000u64;
        let p2_id = Uuid::new_v4();
        let p2 = PendingApproval {
            pending_id: p2_id,
            session_id: Uuid::new_v4(),
            device_id: "ios:phone-2".to_string(),
            app_id: Some("com.example.bank".to_string()),
            action_kind: "tap".to_string(),
            payload_digest: "c".repeat(64),
            created_at_ms: now - 5_000,
            expires_at_ms: now + 25_000,
        };
        let tiles = vec![
            make_tile_snapshot("ios:phone-1", None),
            make_tile_snapshot("ios:phone-2", Some(p2.clone())),
        ];

        let cmd = ModifiersState::SUPER;
        let ctrl = ModifiersState::CONTROL;
        let none = ModifiersState::empty();

        // Focused on phone-1 (no pending approval):
        // - Cmd/Ctrl+Enter is a safe no-op (`None`).
        // - Esc continues to forward `Back` to the phone.
        let f1 = active_pending_approval_for_focused(&tiles, Some("ios:phone-1"), now);
        assert!(f1.is_none());
        for m in [cmd, ctrl] {
            assert_eq!(
                resolve_key_action_with_approval(
                    &Key::Named(NamedKey::Enter),
                    None,
                    m,
                    ElementState::Pressed,
                    f1.is_some(),
                ),
                KeyDispatchAction::None
            );
        }
        assert_eq!(
            resolve_key_action_with_approval(
                &Key::Named(NamedKey::Escape),
                None,
                none,
                ElementState::Pressed,
                f1.is_some(),
            ),
            KeyDispatchAction::SendKey("Back")
        );

        // Focused on phone-2 (active pending approval):
        // - Cmd+Enter and Ctrl+Enter both route `ApprovePending` to phone-2's `p2_id`.
        // - Esc routes `DismissPending` instead of leaking `Back` to phone-2.
        let f2 = active_pending_approval_for_focused(&tiles, Some("ios:phone-2"), now);
        assert_eq!(f2, Some(("ios:phone-2".to_string(), p2_id)));
        for m in [cmd, ctrl] {
            assert_eq!(
                resolve_key_action_with_approval(
                    &Key::Named(NamedKey::Enter),
                    None,
                    m,
                    ElementState::Pressed,
                    f2.is_some(),
                ),
                KeyDispatchAction::ApprovePending
            );
        }
        assert_eq!(
            resolve_key_action_with_approval(
                &Key::Named(NamedKey::Escape),
                None,
                none,
                ElementState::Pressed,
                f2.is_some(),
            ),
            KeyDispatchAction::DismissPending
        );

        // After TTL expiration, phone-2's approval is no longer active so shortcuts revert cleanly.
        let f2_expired =
            active_pending_approval_for_focused(&tiles, Some("ios:phone-2"), p2.expires_at_ms);
        assert!(f2_expired.is_none());
        assert_eq!(
            resolve_key_action_with_approval(
                &Key::Named(NamedKey::Enter),
                None,
                cmd,
                ElementState::Pressed,
                f2_expired.is_some(),
            ),
            KeyDispatchAction::None
        );
        assert_eq!(
            resolve_key_action_with_approval(
                &Key::Named(NamedKey::Escape),
                None,
                none,
                ElementState::Pressed,
                f2_expired.is_some(),
            ),
            KeyDispatchAction::SendKey("Back")
        );
    }

    #[test]
    fn cursor_state_resyncs_immediately_when_approval_bar_appears_dismisses_or_expires() {
        let now = 7_000_000u64;
        let specs = vec![TileSpec {
            device_id: "ios:phone-1".to_string(),
            device_width: 1170,
            device_height: 2532,
            is_desktop: false,
        }];
        let layouts = compute_grid_layout(346.0, 720.0, &specs);
        let tile = &layouts[0];
        let (ax, ay) = tile.approval_approve_center();
        let cursor_phys = (ax as f64 * 2.0, ay as f64 * 2.0);

        // Pointer is stationary inside the focused window over the Approve button spot (currently idle screen).
        let mut st = InteractionState {
            window_focused: true,
            cursor_inside_window: true,
            focused_device: Some("ios:phone-1".to_string()),
            ..Default::default()
        };

        let idle_tiles = vec![make_tile_snapshot("ios:phone-1", None)];
        // Initial idle sync: enters TouchHover, hides OS cursor once, activates GPU SDF circle.
        let eff_init = st.sync_tiles_and_cursor(&idle_tiles, &layouts, None, cursor_phys, 2.0, now);
        assert_eq!(st.cursor_state, CursorState::TouchHover);
        assert!(!st.os_cursor_visible);
        assert_eq!(eff_init.set_os_cursor_visible, Some(false));
        assert!(eff_init.request_redraw);

        // Repeated identical sync emits ZERO redundant set_cursor_visible calls.
        let eff_noop = st.sync_tiles_and_cursor(&idle_tiles, &layouts, None, cursor_phys, 2.0, now);
        assert_eq!(eff_noop, CursorSyncEffects::default());

        // 1. Approval bar appears via poll (ZERO CursorMoved event!) -> immediately restores OS cursor
        //    to ApprovalButton (Pointer) and hides GPU SDF circle.
        let pending = PendingApproval {
            pending_id: Uuid::new_v4(),
            session_id: Uuid::new_v4(),
            device_id: "ios:phone-1".to_string(),
            app_id: Some("com.example.wallet".to_string()),
            action_kind: "text".to_string(),
            payload_digest: "d".repeat(64),
            created_at_ms: now,
            expires_at_ms: now + 30_000,
        };
        let active_tiles = vec![make_tile_snapshot("ios:phone-1", Some(pending.clone()))];
        let eff_show =
            st.sync_tiles_and_cursor(&active_tiles, &layouts, None, cursor_phys, 2.0, now);
        assert_eq!(st.cursor_state, CursorState::ApprovalButton);
        assert!(st.os_cursor_visible);
        assert_eq!(eff_show.set_os_cursor_visible, Some(true));
        assert_eq!(eff_show.set_os_cursor_icon, Some(CursorIcon::Pointer));
        assert!(eff_show.request_redraw);
        assert!(st.active_sdf_cursor(cursor_phys, 2.0).is_none());

        // 2. Approval bar disappears via Dismiss/Approve (ZERO CursorMoved event!) -> reverts to TouchHover.
        let eff_hide = st.sync_tiles_and_cursor(&idle_tiles, &layouts, None, cursor_phys, 2.0, now);
        assert_eq!(st.cursor_state, CursorState::TouchHover);
        assert!(!st.os_cursor_visible);
        assert_eq!(eff_hide.set_os_cursor_visible, Some(false));
        assert!(eff_hide.request_redraw);

        // 3. Approval bar appears again, then expires by TTL (`now = expires_at_ms`, ZERO CursorMoved!) -> reverts to TouchHover.
        let eff_show2 =
            st.sync_tiles_and_cursor(&active_tiles, &layouts, None, cursor_phys, 2.0, now);
        assert_eq!(st.cursor_state, CursorState::ApprovalButton);
        assert!(st.os_cursor_visible);
        assert_eq!(eff_show2.set_os_cursor_visible, Some(true));

        let eff_exp = st.sync_tiles_and_cursor(
            &active_tiles,
            &layouts,
            None,
            cursor_phys,
            2.0,
            pending.expires_at_ms,
        );
        assert_eq!(st.cursor_state, CursorState::TouchHover);
        assert!(!st.os_cursor_visible);
        assert_eq!(eff_exp.set_os_cursor_visible, Some(false));

        // 4. When pointer is outside the window, approval visibility change must NOT hijack Outside cursor.
        let (_, eff_leave) = st.on_cursor_left(cursor_phys, Instant::now());
        assert_eq!(eff_leave.set_os_cursor_visible, Some(true));
        assert_eq!(eff_leave.set_os_cursor_icon, Some(CursorIcon::Default));
        assert!(st.os_cursor_visible);
        assert_eq!(st.cursor_state, CursorState::Outside);

        let eff_outside =
            st.sync_tiles_and_cursor(&active_tiles, &layouts, None, cursor_phys, 2.0, now);
        assert_eq!(eff_outside, CursorSyncEffects::default());
        assert_eq!(st.cursor_state, CursorState::Outside);
        assert!(st.os_cursor_visible);
    }

    #[test]
    fn cursor_state_resyncs_between_touch_hover_and_busy_when_ai_ownership_changes() {
        let now = 8_000_000u64;
        let specs = vec![TileSpec {
            device_id: "android:oppo".to_string(),
            device_width: 1080,
            device_height: 2400,
            is_desktop: false,
        }];
        let layouts = compute_grid_layout(346.0, 720.0, &specs);
        let tile = &layouts[0];
        let cx = tile.screen_rect.x + tile.screen_rect.w * 0.5;
        let cy = tile.screen_rect.y + tile.screen_rect.h * 0.5;
        let cursor_phys = (cx as f64 * 2.0, cy as f64 * 2.0);

        let mut st = InteractionState {
            window_focused: true,
            cursor_inside_window: true,
            focused_device: Some("android:oppo".to_string()),
            ..Default::default()
        };

        let idle_tiles = vec![make_tile_snapshot("android:oppo", None)];
        let mut busy_tile = make_tile_snapshot("android:oppo", None);
        busy_tile.owner = ControlOwner::Ai {
            lease_id: Uuid::new_v4(),
            actor: "agent-test".to_string(),
            acquired_at_ms: now,
        };
        let busy_tiles = vec![busy_tile];

        let eff_enter =
            st.sync_tiles_and_cursor(&idle_tiles, &layouts, None, cursor_phys, 2.0, now);
        assert_eq!(st.cursor_state, CursorState::TouchHover);
        assert_eq!(eff_enter.set_os_cursor_visible, Some(false));

        // Transition TouchHover -> TouchBusy keeps OS cursor hidden (NO redundant hide call!)
        // and triggers an immediate GPU redraw for the amber-gold SDF circle.
        let eff_busy = st.sync_tiles_and_cursor(&busy_tiles, &layouts, None, cursor_phys, 2.0, now);
        assert_eq!(st.cursor_state, CursorState::TouchBusy);
        assert!(!st.os_cursor_visible);
        assert_eq!(eff_busy.set_os_cursor_visible, None);
        assert!(eff_busy.request_redraw);
        assert_eq!(
            st.active_sdf_cursor(cursor_phys, 2.0)
                .map(|c| c.cursor.style),
            Some(TouchCursorStyle::Busy)
        );

        // Transition TouchBusy -> TouchHover also avoids redundant hide calls and redraws cleanly.
        let eff_idle = st.sync_tiles_and_cursor(&idle_tiles, &layouts, None, cursor_phys, 2.0, now);
        assert_eq!(st.cursor_state, CursorState::TouchHover);
        assert!(!st.os_cursor_visible);
        assert_eq!(eff_idle.set_os_cursor_visible, None);
        assert!(eff_idle.request_redraw);
        assert_eq!(
            st.active_sdf_cursor(cursor_phys, 2.0)
                .map(|c| c.cursor.style),
            Some(TouchCursorStyle::Hover)
        );
    }

    #[test]
    fn os_cursor_visibility_state_machine_restores_on_every_exit_without_redundant_calls() {
        let now = 10_000_000u64;
        let specs = vec![
            TileSpec {
                device_id: "android:1".to_string(),
                device_width: 1080,
                device_height: 2400,
                is_desktop: false,
            },
            TileSpec {
                device_id: "ios:2".to_string(),
                device_width: 1170,
                device_height: 2532,
                is_desktop: false,
            },
        ];
        let wl = compute_window_layout(800.0, 720.0, &specs);
        let layouts = &wl.tiles;
        let chrome = &wl.chrome;
        let tile1 = &layouts[0];
        let tile2 = &layouts[1];
        let tiles = vec![
            make_tile_snapshot("android:1", None),
            make_tile_snapshot("ios:2", None),
        ];

        let t1_center = (
            (tile1.screen_rect.x + tile1.screen_rect.w * 0.5) as f64 * 2.0,
            (tile1.screen_rect.y + tile1.screen_rect.h * 0.5) as f64 * 2.0,
        );
        let t1_center_moved = (t1_center.0 + 4.0, t1_center.1 + 2.0);
        let t1_header_close = (
            chrome.close_button.cx as f64 * 2.0,
            chrome.close_button.cy as f64 * 2.0,
        );
        let t1_approve = {
            let (ax, ay) = tile1.approval_approve_center();
            (ax as f64 * 2.0, ay as f64 * 2.0)
        };
        let t2_center = (
            (tile2.screen_rect.x + tile2.screen_rect.w * 0.5) as f64 * 2.0,
            (tile2.screen_rect.y + tile2.screen_rect.h * 0.5) as f64 * 2.0,
        );

        #[derive(Default)]
        struct VisibilityLog {
            hide_calls: usize,
            show_calls: usize,
        }
        impl VisibilityLog {
            fn record(&mut self, eff: CursorSyncEffects) {
                match eff.set_os_cursor_visible {
                    Some(false) => self.hide_calls += 1,
                    Some(true) => self.show_calls += 1,
                    None => {}
                }
            }
            fn counts(&self) -> (usize, usize) {
                (self.hide_calls, self.show_calls)
            }
        }
        let mut vis = VisibilityLog::default();

        // 0. Initial state: OS cursor visible, unfocused, no GPU SDF.
        let mut st = InteractionState::default();
        assert!(st.os_cursor_visible);
        assert_eq!(st.os_cursor_icon, CursorIcon::Default);

        // 1. Unfocused hover inside phone screen MUST NOT hide OS cursor or draw GPU SDF!
        st.cursor_inside_window = true;
        let eff = st.sync_tiles_and_cursor(&tiles, layouts, Some(chrome), t1_center, 2.0, now);
        vis.record(eff);
        assert!(st.os_cursor_visible);
        assert_eq!(vis.counts(), (0, 0));
        assert!(st.active_sdf_cursor(t1_center, 2.0).is_none());

        // 2. Window gains focus -> hides OS cursor ONCE, renders GPU SDF on android:1.
        let eff = st.on_focus_gained(layouts, Some(chrome), t1_center, 2.0);
        vis.record(eff);
        assert!(!st.os_cursor_visible);
        assert_eq!(vis.counts(), (1, 0));
        assert!(eff.request_redraw);
        assert_eq!(
            st.active_sdf_cursor(t1_center, 2.0)
                .map(|c| (c.device_id, c.cursor.style)),
            Some(("android:1", TouchCursorStyle::Hover))
        );

        // 3. Moving inside the screen requests GPU redraw every move with ZERO extra hide calls!
        let eff =
            st.sync_tiles_and_cursor(&tiles, layouts, Some(chrome), t1_center_moved, 2.0, now);
        vis.record(eff);
        assert!(!st.os_cursor_visible);
        assert_eq!(vis.counts(), (1, 0));
        assert!(eff.request_redraw);

        // 4. Entering external top outer header / traffic lights restores OS arrow cursor ONCE
        //    (`CursorIcon::Default`) & hides GPU SDF!
        let eff =
            st.sync_tiles_and_cursor(&tiles, layouts, Some(chrome), t1_header_close, 2.0, now);
        vis.record(eff);
        assert!(st.os_cursor_visible);
        assert_eq!(st.os_cursor_icon, CursorIcon::Default);
        assert_eq!(vis.counts(), (1, 1));
        assert!(eff.request_redraw);
        assert!(st.active_sdf_cursor(t1_header_close, 2.0).is_none());

        // 5. Re-entering screen hides OS cursor again (hide=2, show=1), then moving outside outer
        //    shell bounds restores OS cursor + Default + hides GPU SDF.
        let eff = st.sync_tiles_and_cursor(&tiles, layouts, Some(chrome), t1_center, 2.0, now);
        vis.record(eff);
        assert!(!st.os_cursor_visible);
        assert_eq!(vis.counts(), (2, 1));

        let outside_corner = (1.0, 1.0);
        let eff = st.sync_tiles_and_cursor(&tiles, layouts, Some(chrome), outside_corner, 2.0, now);
        vis.record(eff);
        assert!(st.os_cursor_visible);
        assert_eq!(st.os_cursor_icon, CursorIcon::Default);
        assert_eq!(vis.counts(), (2, 2));
        assert!(st.active_sdf_cursor(outside_corner, 2.0).is_none());

        // 5b. Re-enter screen -> CursorLeft restores OS cursor + Default + hides SDF.
        let eff = st.sync_tiles_and_cursor(&tiles, layouts, Some(chrome), t1_center, 2.0, now);
        vis.record(eff);
        assert!(!st.os_cursor_visible);
        assert_eq!(vis.counts(), (3, 2));

        let (_, eff) = st.on_cursor_left(t1_center, Instant::now());
        vis.record(eff);
        assert!(st.os_cursor_visible);
        assert_eq!(st.os_cursor_icon, CursorIcon::Default);
        assert_eq!(vis.counts(), (3, 3));
        assert!(st.active_sdf_cursor(t1_center, 2.0).is_none());

        // Redundant CursorLeft emits ZERO extra show calls!
        let (_, eff_dup) = st.on_cursor_left(t1_center, Instant::now());
        vis.record(eff_dup);
        assert_eq!(vis.counts(), (3, 3));

        // 6. Re-enter screen -> Focused(false) restores OS cursor + Default + hides SDF.
        st.cursor_inside_window = true;
        let eff = st.sync_tiles_and_cursor(&tiles, layouts, Some(chrome), t1_center, 2.0, now);
        vis.record(eff);
        assert!(!st.os_cursor_visible);
        assert_eq!(vis.counts(), (4, 3));

        let (_, _, eff) = st.on_focus_lost(layouts, t1_center, 2.0, Instant::now());
        vis.record(eff);
        assert!(st.os_cursor_visible);
        assert_eq!(st.os_cursor_icon, CursorIcon::Default);
        assert_eq!(vis.counts(), (4, 4));
        assert!(st.active_sdf_cursor(t1_center, 2.0).is_none());

        // 7. Refocus + hover over bottom approval bar -> restores OS cursor cleanly (Pointer).
        st.cursor_inside_window = true;
        let eff = st.on_focus_gained(layouts, Some(chrome), t1_center, 2.0);
        vis.record(eff);
        assert!(!st.os_cursor_visible);
        assert_eq!(vis.counts(), (5, 4));

        let pending = PendingApproval {
            pending_id: Uuid::new_v4(),
            session_id: Uuid::new_v4(),
            device_id: "android:1".to_string(),
            app_id: Some("com.example.pay".to_string()),
            action_kind: "tap".to_string(),
            payload_digest: "e".repeat(64),
            created_at_ms: now,
            expires_at_ms: now + 30_000,
        };
        let tiles_with_approval = vec![
            make_tile_snapshot("android:1", Some(pending)),
            make_tile_snapshot("ios:2", None),
        ];
        let eff = st.sync_tiles_and_cursor(
            &tiles_with_approval,
            layouts,
            Some(chrome),
            t1_approve,
            2.0,
            now,
        );
        vis.record(eff);
        assert!(st.os_cursor_visible);
        assert_eq!(st.os_cursor_icon, CursorIcon::Pointer);
        assert_eq!(vis.counts(), (5, 5));

        // 8. Hover ios:2 -> active hovered device disconnects leaving only android:1 (pointer now
        //    outside remaining tile bounds) -> IMMEDIATELY restores OS cursor + Default.
        let eff = st.sync_tiles_and_cursor(&tiles, layouts, Some(chrome), t2_center, 2.0, now);
        vis.record(eff);
        assert!(!st.os_cursor_visible);
        assert_eq!(st.cursor_state, CursorState::TouchHover);
        assert_eq!(vis.counts(), (6, 5));

        let only_android_tiles = vec![make_tile_snapshot("android:1", None)];
        let only_android_wl = compute_window_layout(800.0, 720.0, &specs[0..1]);
        let eff = st.sync_tiles_and_cursor(
            &only_android_tiles,
            &only_android_wl.tiles,
            Some(&only_android_wl.chrome),
            t2_center,
            2.0,
            now,
        );
        vis.record(eff);
        assert!(st.os_cursor_visible);
        assert_eq!(st.os_cursor_icon, CursorIcon::Default);
        assert_eq!(st.cursor_state, CursorState::Outside);
        assert_eq!(vis.counts(), (6, 6));
        assert!(st.active_sdf_cursor(t2_center, 2.0).is_none());

        // 8b. Simultaneous disconnect of android:1 + AI ownership flip on ios:2 while hovering ios:2
        //     (PR #63 review edge case): cursor cleanly transitions to TouchBusy on ios:2 with zero lost sync!
        let eff = st.sync_tiles_and_cursor(&tiles, layouts, Some(chrome), t2_center, 2.0, now);
        vis.record(eff);
        assert!(!st.os_cursor_visible);
        assert_eq!(st.cursor_state, CursorState::TouchHover);
        assert_eq!(vis.counts(), (7, 6));

        let mut busy_ios = make_tile_snapshot("ios:2", None);
        busy_ios.owner = ControlOwner::Ai {
            lease_id: Uuid::new_v4(),
            actor: "agent-test".to_string(),
            acquired_at_ms: now,
        };
        let remaining_tiles = vec![busy_ios];
        let remaining_specs = vec![specs[1].clone()];
        let remaining_wl = compute_window_layout(800.0, 720.0, &remaining_specs);
        let rem_center = (
            (remaining_wl.tiles[0].screen_rect.x + remaining_wl.tiles[0].screen_rect.w * 0.5)
                as f64
                * 2.0,
            (remaining_wl.tiles[0].screen_rect.y + remaining_wl.tiles[0].screen_rect.h * 0.5)
                as f64
                * 2.0,
        );
        let eff = st.sync_tiles_and_cursor(
            &remaining_tiles,
            &remaining_wl.tiles,
            Some(&remaining_wl.chrome),
            rem_center,
            2.0,
            now,
        );
        vis.record(eff);
        assert_eq!(st.cursor_state, CursorState::TouchBusy);
        assert!(!st.os_cursor_visible);
        assert_eq!(vis.counts(), (7, 6));
        assert!(eff.request_redraw);

        // 9. Device list becomes empty -> IMMEDIATELY restores OS cursor + Default + hides SDF.
        let eff = st.sync_tiles_and_cursor(&[], &[], None, rem_center, 2.0, now);
        vis.record(eff);
        assert!(st.os_cursor_visible);
        assert_eq!(st.os_cursor_icon, CursorIcon::Default);
        assert_eq!(st.cursor_state, CursorState::Outside);
        assert_eq!(vis.counts(), (7, 7));
        assert!(st.active_sdf_cursor(rem_center, 2.0).is_none());

        // 10. Active SDF on tile -> CloseRequested / shutdown ALWAYS restores OS cursor + Default!
        let eff = st.sync_tiles_and_cursor(
            &remaining_tiles,
            &remaining_wl.tiles,
            Some(&remaining_wl.chrome),
            rem_center,
            2.0,
            now,
        );
        vis.record(eff);
        assert!(!st.os_cursor_visible);
        assert_eq!(vis.counts(), (8, 7));

        let eff = st.on_shutdown(rem_center);
        vis.record(eff);
        assert!(st.os_cursor_visible);
        assert_eq!(st.os_cursor_icon, CursorIcon::Default);
        assert_eq!(st.cursor_state, CursorState::Outside);
        assert_eq!(vis.counts(), (8, 8));
        assert!(st.active_sdf_cursor(rem_center, 2.0).is_none());

        // Double shutdown (e.g. CloseRequested + exiting()) emits ZERO redundant show calls!
        let eff_dup = st.on_shutdown(rem_center);
        vis.record(eff_dup);
        assert_eq!(vis.counts(), (8, 8));
    }

    #[test]
    fn tile_close_hover_survives_sync_and_redraw_avoids_micro_move_redraws_and_resyncs_on_resize_or_disconnect()
     {
        let now_ms_ts = 11_000_000u64;
        let t0 = Instant::now();
        let specs = vec![
            TileSpec {
                device_id: "ios:phone-1".to_string(),
                device_width: 1170,
                device_height: 2532,
                is_desktop: false,
            },
            TileSpec {
                device_id: "android:phone-2".to_string(),
                device_width: 1080,
                device_height: 2400,
                is_desktop: false,
            },
        ];
        let tiles = vec![
            make_tile_snapshot("ios:phone-1", None),
            make_tile_snapshot("android:phone-2", None),
        ];
        let (vw, vh) = compute_ideal_window_size(&specs, 1440.0, 900.0);
        let wl = compute_window_layout(vw, vh, &specs);
        assert_eq!(wl.chrome.tile_close_buttons.len(), 2);
        let btn1 = wl.chrome.tile_close_buttons[1].button;

        let mut st = InteractionState {
            window_focused: true,
            cursor_inside_window: true,
            ..Default::default()
        };

        // 1. Move onto multi-device per-tile close button #1 at 2x Retina DPI.
        let p_center = (btn1.cx as f64 * 2.0, btn1.cy as f64 * 2.0);
        assert!(st.sync_hover_chrome(Some(&wl.chrome), p_center, 2.0, t0));
        assert!(st.hover_chrome.target_revealed());
        assert_eq!(st.hovered_tile_close_idx, Some(1));

        // 2. Immediate `sync_tiles_and_cursor` (called right after `handle_pointer_move` AND
        //    again during `RedrawRequested -> refresh_layout()`) MUST preserve `Some(1)` and
        //    emit ZERO spurious redraws!
        let eff_after_move = st.sync_tiles_and_cursor(
            &tiles,
            &wl.tiles,
            Some(&wl.chrome),
            p_center,
            2.0,
            now_ms_ts,
        );
        assert_eq!(st.hovered_tile_close_idx, Some(1));
        assert!(!eff_after_move.request_redraw);
        assert!(st.os_cursor_visible);
        assert_eq!(st.os_cursor_icon, CursorIcon::Default);

        // Advance reveal animation to settled 1.0, then simulate `RedrawRequested` refresh_layout.
        let (alpha, animating) = st.hover_chrome.advance(t0 + Duration::from_millis(200));
        assert_eq!(alpha, 1.0);
        assert!(!animating);
        let eff_redraw = st.sync_tiles_and_cursor(
            &tiles,
            &wl.tiles,
            Some(&wl.chrome),
            p_center,
            2.0,
            now_ms_ts,
        );
        assert_eq!(st.hovered_tile_close_idx, Some(1));
        assert!(!eff_redraw.request_redraw);

        // 3. Micro-moves strictly within the same per-tile close button MUST NOT trigger spurious
        //    redraws in either `sync_hover_chrome` or `sync_tiles_and_cursor`!
        let p_micro = ((btn1.cx + 1.0) as f64 * 2.0, (btn1.cy - 0.5) as f64 * 2.0);
        assert!(!st.sync_hover_chrome(
            Some(&wl.chrome),
            p_micro,
            2.0,
            t0 + Duration::from_millis(210),
        ));
        assert_eq!(st.hovered_tile_close_idx, Some(1));
        let eff_micro =
            st.sync_tiles_and_cursor(&tiles, &wl.tiles, Some(&wl.chrome), p_micro, 2.0, now_ms_ts);
        assert_eq!(st.hovered_tile_close_idx, Some(1));
        assert!(!eff_micro.request_redraw);

        // 4. Resize / ScaleFactorChanged that moves `p_micro` outside the resized chrome resyncs
        //    hover_chrome target, traffic lights, and hovered_tile_close_idx cleanly!
        let narrow_wl = compute_window_layout(340.0, 720.0, &specs[0..1]);
        assert!(st.sync_hover_chrome(
            Some(&narrow_wl.chrome),
            p_micro,
            2.0,
            t0 + Duration::from_millis(220),
        ));
        assert!(!st.hover_chrome.target_revealed());
        assert!(!st.hovering_traffic_lights);
        assert_eq!(st.hovered_tile_close_idx, None);

        // 5. Re-hover button #1, then disconnect phone-2 (leaving only phone-1):
        //    `sync_tiles_and_cursor` clears `hovered_tile_close_idx` to `None` & requests redraw.
        assert!(st.sync_hover_chrome(
            Some(&wl.chrome),
            p_center,
            2.0,
            t0 + Duration::from_millis(230),
        ));
        assert_eq!(st.hovered_tile_close_idx, Some(1));
        let single_tiles = vec![make_tile_snapshot("ios:phone-1", None)];
        let eff_disc = st.sync_tiles_and_cursor(
            &single_tiles,
            &narrow_wl.tiles,
            Some(&narrow_wl.chrome),
            p_center,
            2.0,
            now_ms_ts,
        );
        assert_eq!(st.hovered_tile_close_idx, None);
        assert!(eff_disc.request_redraw);

        // 6. Re-hover button #1, then `CursorLeft` clears hover state cleanly.
        assert!(st.sync_hover_chrome(
            Some(&wl.chrome),
            p_center,
            2.0,
            t0 + Duration::from_millis(240),
        ));
        assert_eq!(st.hovered_tile_close_idx, Some(1));
        let (had_hover, _) = st.on_cursor_left(p_center, t0 + Duration::from_millis(250));
        assert!(had_hover);
        assert_eq!(st.hovered_tile_close_idx, None);
        assert!(!st.hovering_traffic_lights);
        assert!(!st.hover_chrome.target_revealed());
    }
}
