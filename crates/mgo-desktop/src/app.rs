//! Native `winit` true multi-window frameless transparent desktop mirror & event loop.
//!
//! Architecture:
//! - Every connected phone owns its OWN independent frameless transparent floating `winit::Window`
//!   and lightweight [`SurfaceRenderer`] backed by ONE shared lazily-initialized [`GpuContext`].
//! - Startup with 0 devices displays 1 minimal waiting placeholder window; when Phone 1 connects,
//!   that window seamlessly binds/resizes to Phone 1 (zero extra flashing window); Phone 2..=15
//!   each spawn their own independent floating window using [`WindowPlacementPlanner`] (side-by-side
//!   with ~20pt gap, wrapping cleanly into staggered cascade offsets so windows never stack).
//! - Every `WindowEvent` (`CursorMoved`, `CursorLeft`, `MouseInput`, `MouseWheel`, `KeyboardInput`,
//!   `ModifiersChanged`, `Focused`, `Resized`, `ScaleFactorChanged`, `RedrawRequested`,
//!   `CloseRequested`) routes strictly by `WindowId` to `windows.get_mut(&window_id)`.
//! - Hovering Window A's top 36pt header strip (`y < 36.0`, strictly above `screen_rect`)
//!   smoothly blooms ONLY Window A's single unified dark obsidian frame outward (`+6pt` sides &
//!   bottom, `+36pt` top) from the stationary zero-bezel phone display while fading in macOS
//!   traffic lights (`160ms` ease-out cubic reveal, `180ms` ease-in-out hide, zero idle redraws
//!   once settled, ZERO black border in idle, ZERO nested second frame!); Window B remains
//!   completely idle (`hover_progress == 0.0`).
//! - Clicking Red close (or `CloseRequested` / `Cmd+W`) closes ONLY that phone window, detaches
//!   its session, suppresses hotplug reopening while still plugged in (reopening cleanly after
//!   physical unplug + replug), leaves all other phone windows untouched, and exits the app cleanly
//!   when the LAST open window is closed.
//! - Physically unplugging a phone closes ONLY its window (leaving others untouched); unplugging
//!   ALL phones smoothly transitions back to 1 waiting placeholder window without crashing.

use crate::client::{
    DEFAULT_APPROVAL_POLL_INTERVAL, DaemonClientHandle, TileSnapshot, is_input_error_active,
    is_pending_approval_active,
};
use crate::clipboard::{ClipboardReadError, read_host_clipboard_text_result_async};
use crate::cursor::{
    CursorState, ResolvedCursorTarget, SdfTouchCursor, TouchCursorStyle,
    resolve_cursor_target_with_context, sanitize_scale_factor,
};
use crate::layout::{
    ApprovalPillAction, HeaderAction, OuterChromeLayout, Rect, TileLayout, TileSpec, TopNavButton,
    WindowLayout, WindowPlacementPlanner, compute_ideal_window_size, compute_window_layout,
    hit_test_physical, map_logical_to_device, monitor_work_area_bounds, physical_to_logical,
};
use crate::renderer::{
    GpuContext, INPUT_ERROR_FADE_IN_MS, INPUT_ERROR_FADE_OUT_MS, OuterChromeRenderState,
    SurfaceRenderer,
};
use mgo_core::{ControlOwner, HumanInputEvent, now_ms};
use std::collections::{BTreeMap, HashMap, HashSet};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration as StdDuration, Instant};
use tokio::time::Duration;
use tracing::{error, info, warn};
use uuid::Uuid;
use winit::application::ApplicationHandler;
use winit::dpi::{LogicalPosition, LogicalSize, PhysicalPosition};
use winit::event::{
    ElementState, Ime, KeyEvent, Modifiers, MouseButton, MouseScrollDelta, TouchPhase, WindowEvent,
};
use winit::event_loop::{ActiveEventLoop, ControlFlow, EventLoop};
use winit::keyboard::{Key, KeyCode, ModifiersState, NamedKey, PhysicalKey};
use winit::monitor::MonitorHandle;
#[cfg(target_os = "macos")]
use winit::platform::macos::WindowAttributesExtMacOS;
#[cfg(target_os = "windows")]
use winit::platform::windows::WindowAttributesExtWindows;
#[cfg(target_os = "linux")]
use winit::platform::x11::WindowAttributesExtX11;
use winit::window::{Cursor, CursorIcon, Window, WindowAttributes, WindowId, WindowLevel};

/// Canonical lowercase product & window display name across all platforms.
pub const APP_DISPLAY_NAME: &str = "mgo";

/// Smooth reveal duration for the external macOS outer hover chrome shell (160ms ease-out cubic).
pub const HOVER_CHROME_REVEAL_SECS: f32 = 0.160;
/// Smooth hide duration for the external macOS outer hover chrome shell (180ms ease-in-out cubic).
pub const HOVER_CHROME_HIDE_SECS: f32 = 0.180;
/// Crisp pressed highlight duration (ms) for clicked top-right navigation buttons.
pub const NAV_BUTTON_PRESS_FLASH_MS: u64 = 130;
/// Minimum cadence between consecutive `PointerMove` WS messages (~60Hz) so 120Hz ProMotion drags
/// stay buttery smooth without flooding WebSocket/daemon audit logs. `PointerDown` & `PointerUp`
/// are NEVER throttled or dropped.
pub const POINTER_MOVE_COALESCE_INTERVAL: StdDuration = StdDuration::from_millis(16);
/// Minimum outer hover chrome reveal alpha (`0.15`, reached ~10ms into the 160ms ease-out
/// reveal) before top-bar Close/Minimize/Pin/NavButton clicks become active, preventing blind
/// accidental misfires when clicking the invisible idle 36pt top gutter.
pub const HEADER_INTERACTIVE_MIN_ALPHA: f32 = 0.15;
/// Safety idle timeout for an active continuous scroll gesture whose `TouchPhase::Ended` was
/// dropped by the OS, guaranteeing the virtual finger NEVER gets stuck down.
pub const SCROLL_IDLE_SAFETY_TIMEOUT: StdDuration = StdDuration::from_millis(250);
/// Coalescing debounce window for discrete notched physical mouse-wheel ticks so multi-notch
/// spinning stays ONE smooth continuous drag with a settled zero-fling release.
pub const WHEEL_DEBOUNCE_DURATION: StdDuration = StdDuration::from_millis(140);
/// Minimum stationary pause at the target position before emitting `PointerUp` for a discrete
/// physical mouse wheel so Android's `VelocityTracker` sees ~0 velocity (no violent accidental
/// multi-page fling).
pub const WHEEL_SETTLE_PAUSE: StdDuration = StdDuration::from_millis(55);
/// Fraction of phone screen width/height scrolled per single discrete physical mouse-wheel notch
/// (~10% per detent — predictable, smooth, never jumps multiple pages).
pub const WHEEL_NOTCH_SCREEN_FRACTION: f64 = 0.10;
/// Cap on a single discrete wheel tick's displacement (35% of screen dimension) so OS acceleration
/// spikes cannot teleport across multiple screens.
const WHEEL_SINGLE_TICK_MAX_FRACTION: f64 = 0.35;
/// Minimum elapsed gap before flushing a buffered final `PointerMove` immediately ahead of
/// `PointerUp` so Android's `VelocityTracker` captures the final position without 0ms dt spikes.
const MIN_FINAL_MOVE_GAP: StdDuration = StdDuration::from_millis(2);

/// Returns `true` iff AppKit's live `NSEvent` is a `ScrollWheel` event with a non-zero
/// `momentumPhase` (macOS inertial glide after fingers leave the trackpad).
///
/// Why this is critical: `winit 0.30` maps `NSEvent.momentumPhase == Began` directly onto
/// `TouchPhase::Started` (giving momentum priority over `phase`), which otherwise starts a second
/// synthetic gesture on every single flick and causes double-inertia multi-page jumps on Android
/// and iOS. Because `winit` dispatches `WindowEvent::MouseWheel` synchronously from
/// `-[WinitView scrollWheel:]`, `[NSApp currentEvent]` is the exact live `NSEvent`.
#[cfg(target_os = "macos")]
fn current_scroll_event_is_macos_momentum() -> bool {
    use std::ffi::{c_char, c_void};

    const NSEVENT_TYPE_SCROLL_WHEEL: usize = 22;

    #[link(name = "objc")]
    unsafe extern "C" {
        fn objc_getClass(name: *const c_char) -> *const c_void;
        fn sel_registerName(name: *const c_char) -> *const c_void;
        fn objc_msgSend();
    }

    type MsgSendPtr = unsafe extern "C" fn(*const c_void, *const c_void) -> *const c_void;
    type MsgSendUsize = unsafe extern "C" fn(*const c_void, *const c_void) -> usize;

    unsafe {
        let send_ptr = std::mem::transmute::<*const (), MsgSendPtr>(objc_msgSend as *const ());
        let send_usize = std::mem::transmute::<*const (), MsgSendUsize>(objc_msgSend as *const ());

        let ns_app_cls = objc_getClass(c"NSApplication".as_ptr());
        if ns_app_cls.is_null() {
            return false;
        }
        let app = send_ptr(ns_app_cls, sel_registerName(c"sharedApplication".as_ptr()));
        if app.is_null() {
            return false;
        }
        let ev = send_ptr(app, sel_registerName(c"currentEvent".as_ptr()));
        if ev.is_null() {
            return false;
        }
        let ev_type = send_usize(ev, sel_registerName(c"type".as_ptr()));
        if ev_type != NSEVENT_TYPE_SCROLL_WHEEL {
            return false;
        }
        let momentum_phase = send_usize(ev, sel_registerName(c"momentumPhase".as_ptr()));
        momentum_phase != 0
    }
}

#[cfg(not(target_os = "macos"))]
fn current_scroll_event_is_macos_momentum() -> bool {
    false
}

/// Converts a logical desktop trackpad scroll delta `(dx_logical, dy_logical)` in window points
/// into exact **1:1** device-pixel displacement matching the mirror window's screen-rect scale
/// (ZERO arbitrary amplification). Moving two fingers `100pt` on a `320pt` wide mirror window
/// moves the virtual finger `100/320` of the phone screen width, matching direct dragging 1:1.
pub(crate) fn trackpad_delta_to_device(
    tile: &TileLayout,
    dx_logical: f64,
    dy_logical: f64,
) -> (f64, f64) {
    let max_x = tile.device_width.saturating_sub(1).max(1) as f64;
    let max_y = tile.device_height.saturating_sub(1).max(1) as f64;
    let scale_x = max_x / (tile.screen_rect.w.max(1.0) as f64);
    let scale_y = max_y / (tile.screen_rect.h.max(1.0) as f64);
    (dx_logical * scale_x, dy_logical * scale_y)
}

/// Converts a discrete notched physical mouse-wheel tick `(line_x, line_y)` into a modest,
/// bounded device-pixel displacement (`~10%` of phone screen width/height per detent).
pub(crate) fn wheel_line_delta_to_device(
    tile: &TileLayout,
    line_x: f32,
    line_y: f32,
) -> (f64, f64) {
    let w = tile.device_width.saturating_sub(1).max(1) as f64;
    let h = tile.device_height.saturating_sub(1).max(1) as f64;
    let max_dx = w * WHEEL_SINGLE_TICK_MAX_FRACTION;
    let max_dy = h * WHEEL_SINGLE_TICK_MAX_FRACTION;
    let dx = ((line_x as f64) * w * WHEEL_NOTCH_SCREEN_FRACTION).clamp(-max_dx, max_dx);
    let dy = ((line_y as f64) * h * WHEEL_NOTCH_SCREEN_FRACTION).clamp(-max_dy, max_dy);
    (dx, dy)
}

/// Computes an edge-safe starting touch anchor `(x0, y0)` in device pixels for a continuous
/// scroll gesture initiated with initial displacement `(dx_dev, dy_dev)`:
/// - Keeps the cross-axis anchored on the pointer so horizontal carousels / panes under the cursor
///   are scrolled accurately.
/// - Stays strictly inside Android/iOS system edge-gesture margins (`[12%, 88%]` X, `[10%, 90%]`
///   Y) so trackpad scrolling never accidentally triggers Android edge-Back or Notification Shade.
/// - Guarantees at least `65%` of screen width/height of travel room in the initial swipe
///   direction even when the pointer happens to rest near the trailing bezel.
pub(crate) fn compute_scroll_origin(
    tile: &TileLayout,
    cursor_lx: f32,
    cursor_ly: f32,
    dx_dev: f64,
    dy_dev: f64,
) -> (i32, i32) {
    let max_x = tile.device_width.saturating_sub(1).max(1) as f64;
    let max_y = tile.device_height.saturating_sub(1).max(1) as f64;
    let (cur_x_i, cur_y_i) = map_logical_to_device(tile, cursor_lx, cursor_ly);
    let cur_x = cur_x_i as f64;
    let cur_y = cur_y_i as f64;

    let min_x = max_x * 0.12;
    let hi_x = max_x * 0.88;
    let min_y = max_y * 0.10;
    let hi_y = max_y * 0.90;

    let (ox, oy) = if dx_dev.abs() >= dy_dev.abs() {
        let oy = cur_y.clamp(min_y, hi_y);
        let ox = if dx_dev < 0.0 {
            cur_x.max(max_x * 0.65).clamp(min_x, hi_x)
        } else if dx_dev > 0.0 {
            cur_x.min(max_x * 0.35).clamp(min_x, hi_x)
        } else {
            cur_x.clamp(min_x, hi_x)
        };
        (ox, oy)
    } else {
        let ox = cur_x.clamp(min_x, hi_x);
        let oy = if dy_dev < 0.0 {
            cur_y.max(max_y * 0.65).clamp(min_y, hi_y)
        } else if dy_dev > 0.0 {
            cur_y.min(max_y * 0.35).clamp(min_y, hi_y)
        } else {
            cur_y.clamp(min_y, hi_y)
        };
        (ox, oy)
    };

    (ox.round() as i32, oy.round() as i32)
}

fn device_touch_bounds(tile: &TileLayout) -> (f64, f64, f64, f64) {
    let max_x = tile.device_width.saturating_sub(1).max(1) as f64;
    let max_y = tile.device_height.saturating_sub(1).max(1) as f64;
    let bound_min_x = 1.0_f64.min(max_x);
    let bound_max_x = (max_x - 1.0).max(bound_min_x);
    let bound_min_y = 1.0_f64.min(max_y);
    let bound_max_y = (max_y - 1.0).max(bound_min_y);
    (bound_min_x, bound_max_x, bound_min_y, bound_max_y)
}

fn advance_wheel_position(cur_x: f64, cur_y: f64, target_x: f64, target_y: f64) -> (f64, f64) {
    let rem_x = target_x - cur_x;
    let rem_y = target_y - cur_y;
    let dist = rem_x.hypot(rem_y);
    if dist <= 4.0 {
        return (target_x, target_y);
    }
    let step = (dist * 0.38).max(2.0).min(dist);
    let frac = step / dist;
    (cur_x + rem_x * frac, cur_y + rem_y * frac)
}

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
    /// `Cmd/Ctrl+W`: close ONLY the focused phone window (exits app if it was the last window).
    CloseWindow,
    /// `Cmd/Ctrl+Q`: close all open phone windows and exit cleanly.
    QuitApp,
    /// `Cmd/Ctrl+Tab`: cycle focus to the next open phone window.
    CycleFocus,
    Takeover,
    Release,
    ApprovePending,
    DismissPending,
    PasteClipboard,
    SendKey(&'static str),
    SendText(String),
}

/// Logical width/height (pt) of the synthetic IME caret anchor box passed to
/// `winit::window::Window::set_ime_cursor_area`.
const IME_CURSOR_AREA_SIZE_PT: f32 = 24.0;

/// Computes the logical `(x, y, w, h)` IME cursor area inside a mirror window so the OS
/// Chinese/Japanese/Korean candidate bar anchors near the user's last clicked phone screen point
/// (or lower-center of `screen_rect` before the first click) instead of pinning to `(0, 0)`.
pub fn compute_ime_cursor_area(
    layout: &WindowLayout,
    last_click_logical: Option<(f32, f32)>,
) -> (f64, f64, f64, f64) {
    let screen = layout
        .tile
        .as_ref()
        .map(|t| t.screen_rect)
        .unwrap_or(layout.chrome.bezel_rect);
    let box_w = IME_CURSOR_AREA_SIZE_PT.min(screen.w.max(1.0));
    let box_h = IME_CURSOR_AREA_SIZE_PT.min(screen.h.max(1.0));
    let (anchor_x, anchor_y) = match last_click_logical {
        Some((cx, cy)) if screen.contains(cx, cy) => (cx, cy),
        _ => (screen.x + screen.w * 0.5, screen.y + screen.h * 0.80),
    };
    let max_x = (screen.x + screen.w - box_w).max(screen.x);
    let max_y = (screen.y + screen.h - box_h).max(screen.y);
    let x = (anchor_x - box_w * 0.5).clamp(screen.x, max_x);
    let y = (anchor_y - box_h * 0.5).clamp(screen.y, max_y);
    (x as f64, y as f64, box_w as f64, box_h as f64)
}

fn resolve_shortcut_physical_code(code: KeyCode) -> KeyDispatchAction {
    match code {
        KeyCode::KeyW => KeyDispatchAction::CloseWindow,
        KeyCode::KeyQ => KeyDispatchAction::QuitApp,
        KeyCode::KeyV => KeyDispatchAction::PasteClipboard,
        KeyCode::KeyA => KeyDispatchAction::SendKey("SelectAll"),
        KeyCode::KeyC => KeyDispatchAction::SendKey("Copy"),
        KeyCode::KeyX => KeyDispatchAction::SendKey("Cut"),
        KeyCode::KeyZ => KeyDispatchAction::SendKey("Undo"),
        KeyCode::KeyH => KeyDispatchAction::SendKey("Home"),
        KeyCode::KeyT => KeyDispatchAction::Takeover,
        KeyCode::KeyR => KeyDispatchAction::Release,
        KeyCode::Enter | KeyCode::NumpadEnter => KeyDispatchAction::ApprovePending,
        KeyCode::Tab => KeyDispatchAction::CycleFocus,
        _ => KeyDispatchAction::None,
    }
}

fn resolve_unmodified_physical_fallback(code: KeyCode, shift_held: bool) -> KeyDispatchAction {
    match code {
        KeyCode::Enter | KeyCode::NumpadEnter => KeyDispatchAction::SendKey("Enter"),
        KeyCode::Backspace => KeyDispatchAction::SendKey("Backspace"),
        KeyCode::Escape => KeyDispatchAction::SendKey("Back"),
        KeyCode::Tab => KeyDispatchAction::SendKey("Tab"),
        KeyCode::ArrowUp => KeyDispatchAction::SendKey("ArrowUp"),
        KeyCode::ArrowDown => KeyDispatchAction::SendKey("ArrowDown"),
        KeyCode::ArrowLeft => KeyDispatchAction::SendKey("ArrowLeft"),
        KeyCode::ArrowRight => KeyDispatchAction::SendKey("ArrowRight"),
        KeyCode::Delete => KeyDispatchAction::SendKey("Delete"),
        KeyCode::Home => KeyDispatchAction::SendKey("Home"),
        KeyCode::Numpad0 => KeyDispatchAction::SendText("0".into()),
        KeyCode::Numpad1 => KeyDispatchAction::SendText("1".into()),
        KeyCode::Numpad2 => KeyDispatchAction::SendText("2".into()),
        KeyCode::Numpad3 => KeyDispatchAction::SendText("3".into()),
        KeyCode::Numpad4 => KeyDispatchAction::SendText("4".into()),
        KeyCode::Numpad5 => KeyDispatchAction::SendText("5".into()),
        KeyCode::Numpad6 => KeyDispatchAction::SendText("6".into()),
        KeyCode::Numpad7 => KeyDispatchAction::SendText("7".into()),
        KeyCode::Numpad8 => KeyDispatchAction::SendText("8".into()),
        KeyCode::Numpad9 => KeyDispatchAction::SendText("9".into()),
        KeyCode::Digit0 if !shift_held => KeyDispatchAction::SendText("0".into()),
        KeyCode::Digit1 if !shift_held => KeyDispatchAction::SendText("1".into()),
        KeyCode::Digit2 if !shift_held => KeyDispatchAction::SendText("2".into()),
        KeyCode::Digit3 if !shift_held => KeyDispatchAction::SendText("3".into()),
        KeyCode::Digit4 if !shift_held => KeyDispatchAction::SendText("4".into()),
        KeyCode::Digit5 if !shift_held => KeyDispatchAction::SendText("5".into()),
        KeyCode::Digit6 if !shift_held => KeyDispatchAction::SendText("6".into()),
        KeyCode::Digit7 if !shift_held => KeyDispatchAction::SendText("7".into()),
        KeyCode::Digit8 if !shift_held => KeyDispatchAction::SendText("8".into()),
        KeyCode::Digit9 if !shift_held => KeyDispatchAction::SendText("9".into()),
        _ => KeyDispatchAction::None,
    }
}

/// Translates a `winit` keyboard event (including optional physical keycode fallback for non-Latin
/// / Chinese IME layouts and numpad keys) into a deterministic [`KeyDispatchAction`].
pub fn resolve_key_action_with_physical(
    logical_key: &Key,
    physical_key: Option<PhysicalKey>,
    text: Option<&str>,
    mods: ModifiersState,
    state: ElementState,
) -> KeyDispatchAction {
    if state != ElementState::Pressed {
        return KeyDispatchAction::None;
    }

    let has_cmd_or_ctrl = mods.super_key() || mods.control_key();
    let shortcut_mod = has_cmd_or_ctrl && !mods.alt_key();

    if shortcut_mod {
        let logical_action = match logical_key {
            Key::Character(ch) => match ch.to_ascii_lowercase().as_str() {
                "w" => KeyDispatchAction::CloseWindow,
                "q" => KeyDispatchAction::QuitApp,
                "v" => KeyDispatchAction::PasteClipboard,
                "a" => KeyDispatchAction::SendKey("SelectAll"),
                "c" => KeyDispatchAction::SendKey("Copy"),
                "x" => KeyDispatchAction::SendKey("Cut"),
                "z" => KeyDispatchAction::SendKey("Undo"),
                "h" => KeyDispatchAction::SendKey("Home"),
                "t" => KeyDispatchAction::Takeover,
                "r" => KeyDispatchAction::Release,
                _ => KeyDispatchAction::None,
            },
            Key::Named(NamedKey::Enter) => KeyDispatchAction::ApprovePending,
            Key::Named(NamedKey::Tab) => KeyDispatchAction::CycleFocus,
            _ => KeyDispatchAction::None,
        };
        if logical_action != KeyDispatchAction::None {
            return logical_action;
        }

        // Physical-key fallback for non-Latin / Chinese IME layouts (or control-code logical keys)
        // without overriding distinct Latin ASCII characters on alternative Latin layouts.
        let is_ascii_graphic_char = matches!(
            logical_key,
            Key::Character(ch) if !ch.is_empty() && ch.chars().all(|c| c.is_ascii_graphic())
        );
        if !is_ascii_graphic_char && let Some(PhysicalKey::Code(code)) = physical_key {
            return resolve_shortcut_physical_code(code);
        }
        return KeyDispatchAction::None;
    }

    if has_cmd_or_ctrl {
        return KeyDispatchAction::None;
    }

    if !mods.alt_key() {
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
        if matches!(physical_key, Some(PhysicalKey::Code(KeyCode::NumpadEnter))) {
            return KeyDispatchAction::SendKey("Enter");
        }
    }

    // Printable characters (ASCII, digits, direct full-width CJK punctuation, and Option/Alt
    // composed characters when neither Cmd nor Ctrl is held).
    let raw_text: Option<&str> = match text {
        Some(t) => Some(t),
        None if !mods.alt_key() => match logical_key {
            Key::Named(NamedKey::Space) => Some(" "),
            Key::Character(s) => Some(s.as_str()),
            _ => None,
        },
        None => match logical_key {
            Key::Character(s) if !s.is_ascii() => Some(s.as_str()),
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

    if !mods.alt_key()
        && matches!(logical_key, Key::Unidentified(_))
        && text.is_none()
        && let Some(PhysicalKey::Code(code)) = physical_key
    {
        return resolve_unmodified_physical_fallback(code, mods.shift_key());
    }

    KeyDispatchAction::None
}

/// Translates a `winit` keyboard event into a deterministic [`KeyDispatchAction`].
pub fn resolve_key_action(
    logical_key: &Key,
    text: Option<&str>,
    mods: ModifiersState,
    state: ElementState,
) -> KeyDispatchAction {
    resolve_key_action_with_physical(logical_key, None, text, mods, state)
}

/// Context-aware key resolver accounting for physical keycode fallback AND whether THIS focused
/// phone window currently has an active pending high-risk approval:
/// - `Cmd/Ctrl+Enter` resolves to `ApprovePending` ONLY when an approval is pending (otherwise `None`).
/// - Unmodified `Esc` resolves to `DismissPending` when an approval is pending (otherwise `SendKey("Back")`).
pub fn resolve_key_action_with_physical_and_approval(
    logical_key: &Key,
    physical_key: Option<PhysicalKey>,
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
        && (matches!(logical_key, Key::Named(NamedKey::Escape))
            || matches!(physical_key, Some(PhysicalKey::Code(KeyCode::Escape))))
    {
        return KeyDispatchAction::DismissPending;
    }
    let action = resolve_key_action_with_physical(logical_key, physical_key, text, mods, state);
    if matches!(action, KeyDispatchAction::ApprovePending) && !has_pending_approval {
        return KeyDispatchAction::None;
    }
    action
}

/// Context-aware key resolver accounting for whether THIS focused phone window currently has an
/// active pending high-risk approval:
/// - `Cmd/Ctrl+Enter` resolves to `ApprovePending` ONLY when an approval is pending (otherwise `None`).
/// - Unmodified `Esc` resolves to `DismissPending` when an approval is pending (otherwise `SendKey("Back")`).
pub fn resolve_key_action_with_approval(
    logical_key: &Key,
    text: Option<&str>,
    mods: ModifiersState,
    state: ElementState,
    has_pending_approval: bool,
) -> KeyDispatchAction {
    resolve_key_action_with_physical_and_approval(
        logical_key,
        None,
        text,
        mods,
        state,
        has_pending_approval,
    )
}

/// Outcome of hit-testing a click against THIS phone window's active bottom approval pill.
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

/// Hit-tests `(lx, ly)` against THIS phone window's active (unexpired) pending approval pill.
pub fn route_approval_pill_click(
    tile_snap: Option<&TileSnapshot>,
    tile_layout: Option<&TileLayout>,
    lx: f32,
    ly: f32,
    now: u64,
) -> Option<ApprovalClickOutcome> {
    let tile = tile_snap?;
    let layout = tile_layout?;
    let pending = tile
        .pending_approval
        .as_ref()
        .filter(|p| is_pending_approval_active(p, now))?;
    let action = layout.hit_test_approval_pill(lx, ly)?;
    Some(match action {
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
    })
}

/// Pure deterministic outcome of a left-button press inside ONE independent floating phone window.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PointerPressOutcome {
    /// Close ONLY this phone window.
    CloseWindow,
    /// Minimize ONLY this phone window.
    MinimizeWindow,
    /// 3rd macOS traffic light: toggle per-window Always-on-Top pin state.
    TogglePin,
    /// Top-right navigation button: dispatch key action via 0ms human control.
    NavButton {
        device_id: String,
        button: TopNavButton,
    },
    DragWindow,
    Approval(ApprovalClickOutcome),
    PhoneTouch {
        device_id: String,
        device_x: i32,
        device_y: i32,
    },
    Ignore,
}

/// Routes a left-button press cleanly within ONE phone window with strict priority:
/// 1. External top outer header (`header_rect` — strictly `y < 36.0`, ZERO screen overlap)
/// 2. On-demand bottom high-risk approval pill (only when THIS phone has an active unexpired approval)
/// 3. Live phone screen (`screen_rect`, including the very top status-bar pixel `y == 36.0`)
/// 4. Revealed bloom-on-hover 6pt outer frame margin (or placeholder body) -> smooth window drag
/// 5. Idle transparent exterior -> ignore
pub fn route_pointer_press(
    tile_snap: Option<&TileSnapshot>,
    layout: &WindowLayout,
    hover_chrome_alpha: f32,
    cursor_phys: (f64, f64),
    scale_factor: f64,
    now: u64,
) -> PointerPressOutcome {
    let (lx, ly) = physical_to_logical(cursor_phys.0, cursor_phys.1, scale_factor);

    // 1. Strictly external top outer header (traffic lights + top-right nav + drag handle, `y < 36.0`).
    //    Gate interactive header buttons on `hover_chrome_alpha > HEADER_INTERACTIVE_MIN_ALPHA`
    //    so blind clicks in the invisible idle top gutter NEVER misfire Close/Minimize/Pin/Nav,
    //    while mid-reveal hovers (~10ms+ into the 160ms ease-out bloom) click crisply!
    if hover_chrome_alpha > HEADER_INTERACTIVE_MIN_ALPHA
        && let Some(action) = layout.chrome.hit_test_header(lx, ly)
    {
        return match action {
            HeaderAction::CloseWindow => PointerPressOutcome::CloseWindow,
            HeaderAction::MinimizeWindow => PointerPressOutcome::MinimizeWindow,
            HeaderAction::TogglePin => PointerPressOutcome::TogglePin,
            HeaderAction::NavButton(button) => match layout.tile.as_ref() {
                Some(tile) => PointerPressOutcome::NavButton {
                    device_id: tile.device_id.clone(),
                    button,
                },
                None => PointerPressOutcome::DragWindow,
            },
            HeaderAction::DragWindow => PointerPressOutcome::DragWindow,
        };
    }

    // 2. On-demand bottom high-risk approval pill strictly before phone screen hit-testing.
    if let Some(outcome) = route_approval_pill_click(tile_snap, layout.tile.as_ref(), lx, ly, now) {
        return PointerPressOutcome::Approval(outcome);
    }

    // 3. Inside live phone display -> ALWAYS dispatch phone touch (never closes/minimizes/drags!).
    if let Some(hit) = hit_test_physical(
        layout.tile.as_ref(),
        cursor_phys.0,
        cursor_phys.1,
        scale_factor,
    ) {
        let in_rounded_screen = layout
            .tile
            .as_ref()
            .is_some_and(|t| t.contains_rounded_screen(lx, ly));
        if hit.in_screen && in_rounded_screen {
            return PointerPressOutcome::PhoneTouch {
                device_id: hit.device_id,
                device_x: hit.device_x,
                device_y: hit.device_y,
            };
        }
        if layout
            .tile
            .as_ref()
            .is_some_and(|t| t.contains_rounded_bezel(lx, ly))
        {
            return PointerPressOutcome::DragWindow;
        }
    }

    // 4. Revealed bloom-on-hover 6pt outer frame margin (or placeholder body) -> drag window cleanly.
    if layout.tile.is_none() && layout.chrome.contains_rounded_shell(lx, ly) {
        return PointerPressOutcome::DragWindow;
    }
    if hover_chrome_alpha > HEADER_INTERACTIVE_MIN_ALPHA
        && layout.chrome.contains_rounded_shell(lx, ly)
    {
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

/// Timestamp-driven smooth opacity state machine for ONE window's external macOS outer hover chrome.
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

/// Returns `(device_id, pending_id)` for THIS phone window iff it has an active (unexpired)
/// pending high-risk approval at `now`.
pub fn active_pending_approval_for_window(
    tile: Option<&TileSnapshot>,
    now: u64,
) -> Option<(String, Uuid)> {
    let tile = tile?;
    let pending = tile
        .pending_approval
        .as_ref()
        .filter(|p| is_pending_approval_active(p, now))?;
    Some((tile.descriptor.id.clone(), pending.pending_id))
}

/// Deterministic reconciliation plan computed purely from open windows vs live connected devices.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReconcilePlan<W> {
    /// Unplugged phone windows that must be closed while other windows remain alive.
    pub close_windows: Vec<W>,
    /// When ALL phones are physically unplugged, transition this ONE remaining window smoothly
    /// back into the waiting placeholder (`device_id = None`) instead of crashing/exiting.
    pub reset_to_placeholder: Option<W>,
    /// When an open waiting placeholder exists and Phone 1 connects, seamlessly bind it here
    /// (zero extra flashing window!).
    pub bind_placeholder: Option<(W, String)>,
    /// Newly connected devices (Phone 2..=15) that must spawn fresh independent floating windows.
    pub spawn_devices: Vec<String>,
}

/// Pure, unit-tested multi-window reconciliation planner covering startup, hotplug attach,
/// user-dismissal suppression, and physical unplug transitions.
pub fn plan_device_reconciliation<W: Copy + Ord>(
    open_windows: &[(W, Option<&str>)],
    live_device_ids: &[&str],
    user_dismissed_devices: &HashSet<String>,
) -> ReconcilePlan<W> {
    let effective_live: Vec<&str> = live_device_ids
        .iter()
        .copied()
        .filter(|id| !user_dismissed_devices.contains(*id))
        .collect();
    let effective_set: HashSet<&str> = effective_live.iter().copied().collect();

    let mut bound_devices: HashSet<&str> = HashSet::new();
    let mut unplugged_windows: Vec<W> = Vec::new();
    let mut placeholders: Vec<W> = Vec::new();

    for &(wid, dev_opt) in open_windows {
        match dev_opt {
            Some(dev_id) => {
                if effective_set.contains(dev_id) {
                    bound_devices.insert(dev_id);
                } else {
                    unplugged_windows.push(wid);
                }
            }
            None => placeholders.push(wid),
        }
    }

    let mut new_devices: Vec<String> = effective_live
        .iter()
        .filter(|id| !bound_devices.contains(*id))
        .map(|id| (*id).to_string())
        .collect();

    // Seamlessly bind an existing waiting placeholder to the first newly connected phone!
    let mut bind_placeholder = None;
    let mut remaining_placeholders = placeholders;
    if !new_devices.is_empty() && !remaining_placeholders.is_empty() {
        let placeholder_win = remaining_placeholders.remove(0);
        let first_dev = new_devices.remove(0);
        bind_placeholder = Some((placeholder_win, first_dev));
    }

    // Any extra stale placeholder windows beyond 1 are closed.
    let mut close_windows = Vec::new();
    let mut reset_to_placeholder = None;

    if effective_live.is_empty() {
        // ALL phones physically unplugged (or 0 devices connected): keep strictly 1 waiting
        // placeholder window (reusing an existing placeholder or transitioning the first
        // unplugged phone window smoothly back to placeholder).
        if !remaining_placeholders.is_empty() {
            // Keep first placeholder, close any duplicates and all unplugged phone windows.
            close_windows.extend(remaining_placeholders.into_iter().skip(1));
            close_windows.extend(unplugged_windows);
        } else if !unplugged_windows.is_empty() {
            reset_to_placeholder = Some(unplugged_windows[0]);
            close_windows.extend(unplugged_windows.into_iter().skip(1));
        }
    } else {
        // At least 1 phone is active: close any unplugged phone windows & leftover placeholders.
        close_windows.extend(remaining_placeholders);
        close_windows.extend(unplugged_windows);
    }

    ReconcilePlan {
        close_windows,
        reset_to_placeholder,
        bind_placeholder,
        spawn_devices: new_devices,
    }
}

/// Pure, unit-testable multi-window coordinator tracking independent per-window state,
/// `user_dismissed_devices`, close semantics, and hotplug unplug/replug lifecycle without a GUI.
#[derive(Debug, Default)]
pub struct MultiWindowCoordinator<W: Copy + Ord> {
    pub windows: BTreeMap<W, CoordinatorWindow>,
    pub user_dismissed_devices: HashSet<String>,
}

#[derive(Debug, Default)]
pub struct CoordinatorWindow {
    pub device_id: Option<String>,
    pub input: InteractionState,
    pub layout: Option<WindowLayout>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CloseWindowOutcome {
    pub dismissed_device_id: Option<String>,
    pub should_exit_app: bool,
}

impl<W: Copy + Ord> MultiWindowCoordinator<W> {
    pub fn open_placeholder(&mut self, wid: W) {
        self.windows.insert(wid, CoordinatorWindow::default());
    }

    /// Reconciles connected device list against open windows:
    /// - Forgets any dismissed device that was physically unplugged (`!all_connected_ids.contains(id)`)
    ///   so plugging it back in later opens a fresh mirror window!
    /// - Returns the [`ReconcilePlan`] and applies placeholder bind / close / reset transitions;
    ///   newly spawned window IDs are supplied by `next_window_id`.
    pub fn reconcile<F>(
        &mut self,
        all_connected_ids: &[&str],
        mut next_window_id: F,
    ) -> ReconcilePlan<W>
    where
        F: FnMut() -> W,
    {
        let connected_set: HashSet<&str> = all_connected_ids.iter().copied().collect();
        self.user_dismissed_devices
            .retain(|id| connected_set.contains(id.as_str()));

        let snapshot_open: Vec<(W, Option<&str>)> = self
            .windows
            .iter()
            .map(|(&wid, w)| (wid, w.device_id.as_deref()))
            .collect();
        let plan = plan_device_reconciliation(
            &snapshot_open,
            all_connected_ids,
            &self.user_dismissed_devices,
        );

        if let Some((wid, ref dev_id)) = plan.bind_placeholder
            && let Some(win) = self.windows.get_mut(&wid)
        {
            win.device_id = Some(dev_id.clone());
        }

        for dev_id in &plan.spawn_devices {
            let wid = next_window_id();
            self.windows.insert(
                wid,
                CoordinatorWindow {
                    device_id: Some(dev_id.clone()),
                    input: InteractionState::default(),
                    layout: None,
                },
            );
        }

        if let Some(wid) = plan.reset_to_placeholder
            && let Some(win) = self.windows.get_mut(&wid)
        {
            win.device_id = None;
            let _ = win.input.reset_for_placeholder(Instant::now());
        }

        for wid in &plan.close_windows {
            self.windows.remove(wid);
        }

        plan
    }

    /// User closes ONLY `wid` (Red traffic light, `CloseRequested`, or `Cmd/Ctrl+W`):
    /// - Records its `device_id` in `user_dismissed_devices` so hotplug does not reopen it while
    ///   still plugged in.
    /// - Leaves all other windows 100% alive and uninterrupted.
    /// - Returns `should_exit_app = true` ONLY when the LAST open window is closed.
    pub fn close_window(&mut self, wid: W) -> CloseWindowOutcome {
        let dismissed_device_id =
            self.windows
                .remove(&wid)
                .and_then(|w| w.device_id)
                .inspect(|id| {
                    self.user_dismissed_devices.insert(id.clone());
                });
        CloseWindowOutcome {
            dismissed_device_id,
            should_exit_app: self.windows.is_empty(),
        }
    }
}

/// Continuous 1:1 scroll-to-touch gesture tracker for one independent phone window.
///
/// Supports both:
/// - **Precise trackpad (`MouseScrollDelta::PixelDelta`)**: maps two-finger displacement 1:1 into
///   phone screen pixels as ONE continuous finger contact (`PointerDown -> real-time PointerMoves
///   -> PointerUp`) while strictly ignoring post-lift macOS `momentumPhase` inertia events so
///   Android/iOS receives exact human distance, force, and velocity without double-inertia
///   multi-screen jumps.
/// - **Discrete physical mouse wheel (`MouseScrollDelta::LineDelta`)**: coalesces rapid wheel
///   notches into ONE smooth eased drag (~10% screen per detent) with a brief settled pause before
///   `PointerUp` so notched scrolling never fires violent accidental multi-page flings.
#[derive(Debug, Default)]
pub(crate) struct ContinuousScrollState {
    phase: ScrollPhaseInner,
}

#[derive(Debug, Default)]
enum ScrollPhaseInner {
    #[default]
    Idle,
    TrackpadArmed {
        device_id: String,
        pending_dx_dev: f64,
        pending_dy_dev: f64,
        last_event_at: Instant,
    },
    TrackpadDown {
        device_id: String,
        current_x: f64,
        current_y: f64,
        min_x: f64,
        max_x: f64,
        min_y: f64,
        max_y: f64,
        last_sent_x: i32,
        last_sent_y: i32,
        last_sent_at: Instant,
        sent_any_move: bool,
        pending_move: bool,
        last_event_at: Instant,
    },
    MouseWheelDown {
        device_id: String,
        current_x: f64,
        current_y: f64,
        target_x: f64,
        target_y: f64,
        min_x: f64,
        max_x: f64,
        min_y: f64,
        max_y: f64,
        last_sent_x: i32,
        last_sent_y: i32,
        last_sent_at: Instant,
        last_moved_at: Instant,
        last_event_at: Instant,
        release_at: Instant,
    },
}

impl ContinuousScrollState {
    #[cfg(test)]
    pub(crate) fn is_pointer_down(&self) -> bool {
        matches!(
            self.phase,
            ScrollPhaseInner::TrackpadDown { .. } | ScrollPhaseInner::MouseWheelDown { .. }
        )
    }

    /// Cancels any active scroll gesture synchronously. If a virtual finger is currently down,
    /// returns `Some((device_id, PointerUp))` so the caller can release it BEFORE starting a new
    /// `PhoneTouch`, losing focus, or closing the window.
    pub(crate) fn cancel(&mut self) -> Option<(String, HumanInputEvent)> {
        match std::mem::take(&mut self.phase) {
            ScrollPhaseInner::TrackpadDown {
                device_id,
                current_x,
                current_y,
                ..
            }
            | ScrollPhaseInner::MouseWheelDown {
                device_id,
                current_x,
                current_y,
                ..
            } => Some((
                device_id,
                HumanInputEvent::PointerUp {
                    x: current_x.round() as i32,
                    y: current_y.round() as i32,
                },
            )),
            ScrollPhaseInner::Idle | ScrollPhaseInner::TrackpadArmed { .. } => None,
        }
    }

    /// Earliest `Instant` at which `tick()` has work to do (60Hz move flush, smooth wheel ease
    /// step, settled wheel release, or 250ms stuck-finger safety timeout).
    pub(crate) fn next_deadline(&self) -> Option<Instant> {
        match &self.phase {
            ScrollPhaseInner::Idle => None,
            ScrollPhaseInner::TrackpadArmed { last_event_at, .. } => {
                Some(*last_event_at + SCROLL_IDLE_SAFETY_TIMEOUT)
            }
            ScrollPhaseInner::TrackpadDown {
                last_sent_at,
                pending_move,
                last_event_at,
                ..
            } => {
                let safety = *last_event_at + SCROLL_IDLE_SAFETY_TIMEOUT;
                if *pending_move {
                    Some((*last_sent_at + POINTER_MOVE_COALESCE_INTERVAL).min(safety))
                } else {
                    Some(safety)
                }
            }
            ScrollPhaseInner::MouseWheelDown {
                current_x,
                current_y,
                target_x,
                target_y,
                last_sent_at,
                last_moved_at,
                release_at,
                ..
            } => {
                if (*current_x - *target_x).hypot(*current_y - *target_y) > 0.5 {
                    Some(*last_sent_at + POINTER_MOVE_COALESCE_INTERVAL)
                } else {
                    Some((*release_at).max(*last_moved_at + WHEEL_SETTLE_PAUSE))
                }
            }
        }
    }

    /// Advances scheduled coalesced moves, discrete mouse-wheel easing steps, settled wheel
    /// releases, and the 250ms idle safety timeout.
    pub(crate) fn tick(&mut self, now: Instant) -> Vec<(String, HumanInputEvent)> {
        let mut out = Vec::new();
        match &mut self.phase {
            ScrollPhaseInner::Idle => {}
            ScrollPhaseInner::TrackpadArmed { last_event_at, .. } => {
                if now.saturating_duration_since(*last_event_at) >= SCROLL_IDLE_SAFETY_TIMEOUT {
                    self.phase = ScrollPhaseInner::Idle;
                }
            }
            ScrollPhaseInner::TrackpadDown {
                device_id,
                current_x,
                current_y,
                last_sent_x,
                last_sent_y,
                last_sent_at,
                sent_any_move,
                pending_move,
                last_event_at,
                ..
            } => {
                let cx = current_x.round() as i32;
                let cy = current_y.round() as i32;
                if now.saturating_duration_since(*last_event_at) >= SCROLL_IDLE_SAFETY_TIMEOUT {
                    let dev = device_id.clone();
                    if (*pending_move || (cx, cy) != (*last_sent_x, *last_sent_y))
                        && (!*sent_any_move
                            || now.saturating_duration_since(*last_sent_at) >= MIN_FINAL_MOVE_GAP)
                    {
                        out.push((dev.clone(), HumanInputEvent::PointerMove { x: cx, y: cy }));
                    }
                    out.push((dev, HumanInputEvent::PointerUp { x: cx, y: cy }));
                    self.phase = ScrollPhaseInner::Idle;
                } else if *pending_move
                    && now.saturating_duration_since(*last_sent_at)
                        >= POINTER_MOVE_COALESCE_INTERVAL
                {
                    *pending_move = false;
                    if (cx, cy) != (*last_sent_x, *last_sent_y) {
                        *last_sent_x = cx;
                        *last_sent_y = cy;
                        *last_sent_at = now;
                        *sent_any_move = true;
                        out.push((
                            device_id.clone(),
                            HumanInputEvent::PointerMove { x: cx, y: cy },
                        ));
                    }
                }
            }
            ScrollPhaseInner::MouseWheelDown {
                device_id,
                current_x,
                current_y,
                target_x,
                target_y,
                last_sent_x,
                last_sent_y,
                last_sent_at,
                last_moved_at,
                last_event_at,
                release_at,
                ..
            } => {
                let dist = (*current_x - *target_x).hypot(*current_y - *target_y);
                if dist > 0.5 {
                    if now.saturating_duration_since(*last_sent_at)
                        >= POINTER_MOVE_COALESCE_INTERVAL
                    {
                        let (nx, ny) =
                            advance_wheel_position(*current_x, *current_y, *target_x, *target_y);
                        *current_x = nx;
                        *current_y = ny;
                        let cx = nx.round() as i32;
                        let cy = ny.round() as i32;
                        *last_sent_at = now;
                        if (cx, cy) != (*last_sent_x, *last_sent_y) {
                            *last_sent_x = cx;
                            *last_sent_y = cy;
                            *last_moved_at = now;
                            out.push((
                                device_id.clone(),
                                HumanInputEvent::PointerMove { x: cx, y: cy },
                            ));
                        }
                    }
                } else {
                    let settled = now >= *release_at
                        && now.saturating_duration_since(*last_moved_at) >= WHEEL_SETTLE_PAUSE;
                    let timed_out = now.saturating_duration_since(*last_event_at)
                        >= SCROLL_IDLE_SAFETY_TIMEOUT * 2;
                    if settled || timed_out {
                        let dev = device_id.clone();
                        let cx = current_x.round() as i32;
                        let cy = current_y.round() as i32;
                        out.push((dev, HumanInputEvent::PointerUp { x: cx, y: cy }));
                        self.phase = ScrollPhaseInner::Idle;
                    }
                }
            }
        }
        out
    }

    /// Processes a `winit` `MouseWheel` event into ordered touch events (`PointerDown`,
    /// `PointerMove`, `PointerUp`). Pure & deterministic for unit testing.
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn on_wheel_event(
        &mut self,
        tile: &TileLayout,
        cursor_lx: f32,
        cursor_ly: f32,
        delta: MouseScrollDelta,
        scale_factor: f64,
        phase: TouchPhase,
        is_macos_momentum: bool,
        now: Instant,
    ) -> Vec<(String, HumanInputEvent)> {
        let mut out = Vec::new();
        let sf = sanitize_scale_factor(scale_factor);

        match delta {
            MouseScrollDelta::PixelDelta(pos) => {
                if !pos.x.is_finite() || !pos.y.is_finite() {
                    return out;
                }
                if is_macos_momentum {
                    // macOS inertial momentum after fingers lift: NEVER start or advance a touch
                    // gesture (prevents double-inertia multi-screen jumps). If a live trackpad
                    // touch somehow missed its `Ended` event, cleanly release it now.
                    if matches!(self.phase, ScrollPhaseInner::TrackpadDown { .. })
                        && let Some(up) = self.cancel()
                    {
                        out.push(up);
                    } else if matches!(self.phase, ScrollPhaseInner::TrackpadArmed { .. }) {
                        self.phase = ScrollPhaseInner::Idle;
                    }
                    return out;
                }

                let (dx_dev, dy_dev) = trackpad_delta_to_device(tile, pos.x / sf, pos.y / sf);
                match phase {
                    TouchPhase::Started => {
                        let same_armed = matches!(
                            &self.phase,
                            ScrollPhaseInner::TrackpadArmed { device_id, .. }
                                if device_id == &tile.device_id
                        );
                        if !same_armed {
                            if let Some(up) = self.cancel() {
                                out.push(up);
                            }
                            self.phase = ScrollPhaseInner::TrackpadArmed {
                                device_id: tile.device_id.clone(),
                                pending_dx_dev: 0.0,
                                pending_dy_dev: 0.0,
                                last_event_at: now,
                            };
                        }
                        if dx_dev != 0.0 || dy_dev != 0.0 {
                            self.apply_trackpad_motion(
                                tile, cursor_lx, cursor_ly, dx_dev, dy_dev, now, &mut out,
                            );
                        }
                    }
                    TouchPhase::Moved => {
                        // Only advance an active (`Armed` or `Down`) trackpad gesture on the same
                        // device — strictly ignores post-`Ended` momentum `Moved` events on all OSes.
                        let matches_active = matches!(
                            &self.phase,
                            ScrollPhaseInner::TrackpadArmed { device_id, .. }
                            | ScrollPhaseInner::TrackpadDown { device_id, .. }
                                if device_id == &tile.device_id
                        );
                        if matches_active {
                            self.apply_trackpad_motion(
                                tile, cursor_lx, cursor_ly, dx_dev, dy_dev, now, &mut out,
                            );
                        }
                    }
                    TouchPhase::Ended | TouchPhase::Cancelled => {
                        if matches!(self.phase, ScrollPhaseInner::MouseWheelDown { .. }) {
                            return out;
                        }
                        match std::mem::take(&mut self.phase) {
                            ScrollPhaseInner::TrackpadDown {
                                device_id,
                                mut current_x,
                                mut current_y,
                                min_x,
                                max_x,
                                min_y,
                                max_y,
                                last_sent_x,
                                last_sent_y,
                                last_sent_at,
                                sent_any_move,
                                mut pending_move,
                                ..
                            } => {
                                if phase == TouchPhase::Ended && (dx_dev != 0.0 || dy_dev != 0.0) {
                                    current_x = (current_x + dx_dev).clamp(min_x, max_x);
                                    current_y = (current_y + dy_dev).clamp(min_y, max_y);
                                    if (current_x.round() as i32, current_y.round() as i32)
                                        != (last_sent_x, last_sent_y)
                                    {
                                        pending_move = true;
                                    }
                                }
                                let cx = current_x.round() as i32;
                                let cy = current_y.round() as i32;
                                if (pending_move || (cx, cy) != (last_sent_x, last_sent_y))
                                    && (!sent_any_move
                                        || now.saturating_duration_since(last_sent_at)
                                            >= MIN_FINAL_MOVE_GAP)
                                {
                                    out.push((
                                        device_id.clone(),
                                        HumanInputEvent::PointerMove { x: cx, y: cy },
                                    ));
                                }
                                out.push((device_id, HumanInputEvent::PointerUp { x: cx, y: cy }));
                            }
                            ScrollPhaseInner::Idle
                            | ScrollPhaseInner::TrackpadArmed { .. }
                            | ScrollPhaseInner::MouseWheelDown { .. } => {}
                        }
                    }
                }
            }
            MouseScrollDelta::LineDelta(lx, ly) => {
                if is_macos_momentum || !lx.is_finite() || !ly.is_finite() {
                    return out;
                }
                let (dx_dev, dy_dev) = wheel_line_delta_to_device(tile, lx, ly);
                if dx_dev.hypot(dy_dev) < 1.0 {
                    return out;
                }
                let same_wheel = matches!(
                    &self.phase,
                    ScrollPhaseInner::MouseWheelDown { device_id, .. }
                        if device_id == &tile.device_id
                );
                if same_wheel {
                    if let ScrollPhaseInner::MouseWheelDown {
                        device_id,
                        current_x,
                        current_y,
                        target_x,
                        target_y,
                        min_x,
                        max_x,
                        min_y,
                        max_y,
                        last_sent_x,
                        last_sent_y,
                        last_sent_at,
                        last_moved_at,
                        last_event_at,
                        release_at,
                    } = &mut self.phase
                    {
                        *target_x = (*target_x + dx_dev).clamp(*min_x, *max_x);
                        *target_y = (*target_y + dy_dev).clamp(*min_y, *max_y);
                        *last_event_at = now;
                        *release_at = now + WHEEL_DEBOUNCE_DURATION;
                        if now.saturating_duration_since(*last_sent_at)
                            >= POINTER_MOVE_COALESCE_INTERVAL
                        {
                            let (nx, ny) = advance_wheel_position(
                                *current_x, *current_y, *target_x, *target_y,
                            );
                            *current_x = nx;
                            *current_y = ny;
                            let cx = nx.round() as i32;
                            let cy = ny.round() as i32;
                            *last_sent_at = now;
                            if (cx, cy) != (*last_sent_x, *last_sent_y) {
                                *last_sent_x = cx;
                                *last_sent_y = cy;
                                *last_moved_at = now;
                                out.push((
                                    device_id.clone(),
                                    HumanInputEvent::PointerMove { x: cx, y: cy },
                                ));
                            }
                        }
                    }
                } else {
                    if let Some(up) = self.cancel() {
                        out.push(up);
                    }
                    let (ox, oy) =
                        compute_scroll_origin(tile, cursor_lx, cursor_ly, dx_dev, dy_dev);
                    let (min_x, max_x, min_y, max_y) = device_touch_bounds(tile);
                    let target_x = (ox as f64 + dx_dev).clamp(min_x, max_x);
                    let target_y = (oy as f64 + dy_dev).clamp(min_y, max_y);
                    out.push((
                        tile.device_id.clone(),
                        HumanInputEvent::PointerDown { x: ox, y: oy },
                    ));
                    let (nx, ny) = advance_wheel_position(ox as f64, oy as f64, target_x, target_y);
                    let cx = nx.round() as i32;
                    let cy = ny.round() as i32;
                    let (last_sent_x, last_sent_y) = if (cx, cy) != (ox, oy) {
                        out.push((
                            tile.device_id.clone(),
                            HumanInputEvent::PointerMove { x: cx, y: cy },
                        ));
                        (cx, cy)
                    } else {
                        (ox, oy)
                    };
                    self.phase = ScrollPhaseInner::MouseWheelDown {
                        device_id: tile.device_id.clone(),
                        current_x: nx,
                        current_y: ny,
                        target_x,
                        target_y,
                        min_x,
                        max_x,
                        min_y,
                        max_y,
                        last_sent_x,
                        last_sent_y,
                        last_sent_at: now,
                        last_moved_at: now,
                        last_event_at: now,
                        release_at: now + WHEEL_DEBOUNCE_DURATION,
                    };
                }
            }
        }

        out
    }

    #[allow(clippy::too_many_arguments)]
    fn apply_trackpad_motion(
        &mut self,
        tile: &TileLayout,
        cursor_lx: f32,
        cursor_ly: f32,
        dx_dev: f64,
        dy_dev: f64,
        now: Instant,
        out: &mut Vec<(String, HumanInputEvent)>,
    ) {
        match &mut self.phase {
            ScrollPhaseInner::TrackpadArmed {
                device_id,
                pending_dx_dev,
                pending_dy_dev,
                last_event_at,
            } => {
                *pending_dx_dev += dx_dev;
                *pending_dy_dev += dy_dev;
                *last_event_at = now;
                if pending_dx_dev.hypot(*pending_dy_dev) >= 1.0 {
                    let total_dx = *pending_dx_dev;
                    let total_dy = *pending_dy_dev;
                    let dev = device_id.clone();
                    let (ox, oy) =
                        compute_scroll_origin(tile, cursor_lx, cursor_ly, total_dx, total_dy);
                    let (min_x, max_x, min_y, max_y) = device_touch_bounds(tile);
                    let cur_x = (ox as f64 + total_dx).clamp(min_x, max_x);
                    let cur_y = (oy as f64 + total_dy).clamp(min_y, max_y);
                    let cx = cur_x.round() as i32;
                    let cy = cur_y.round() as i32;
                    out.push((dev.clone(), HumanInputEvent::PointerDown { x: ox, y: oy }));
                    let (last_sent_x, last_sent_y, sent_any_move) = if (cx, cy) != (ox, oy) {
                        out.push((dev.clone(), HumanInputEvent::PointerMove { x: cx, y: cy }));
                        (cx, cy, true)
                    } else {
                        (ox, oy, false)
                    };
                    self.phase = ScrollPhaseInner::TrackpadDown {
                        device_id: dev,
                        current_x: cur_x,
                        current_y: cur_y,
                        min_x,
                        max_x,
                        min_y,
                        max_y,
                        last_sent_x,
                        last_sent_y,
                        last_sent_at: now,
                        sent_any_move,
                        pending_move: false,
                        last_event_at: now,
                    };
                }
            }
            ScrollPhaseInner::TrackpadDown {
                device_id,
                current_x,
                current_y,
                min_x,
                max_x,
                min_y,
                max_y,
                last_sent_x,
                last_sent_y,
                last_sent_at,
                sent_any_move,
                pending_move,
                last_event_at,
            } => {
                *current_x = (*current_x + dx_dev).clamp(*min_x, *max_x);
                *current_y = (*current_y + dy_dev).clamp(*min_y, *max_y);
                *last_event_at = now;
                let cx = current_x.round() as i32;
                let cy = current_y.round() as i32;
                if (cx, cy) != (*last_sent_x, *last_sent_y) {
                    if now.saturating_duration_since(*last_sent_at)
                        >= POINTER_MOVE_COALESCE_INTERVAL
                    {
                        *last_sent_x = cx;
                        *last_sent_y = cy;
                        *last_sent_at = now;
                        *sent_any_move = true;
                        *pending_move = false;
                        out.push((
                            device_id.clone(),
                            HumanInputEvent::PointerMove { x: cx, y: cy },
                        ));
                    } else {
                        *pending_move = true;
                    }
                }
            }
            ScrollPhaseInner::Idle | ScrollPhaseInner::MouseWheelDown { .. } => {}
        }
    }
}

/// Side-effect commands emitted by [`InteractionState`] when OS cursor visibility,
/// OS cursor icon, or GPU SDF touch-circle rendering state changes on THIS window.
#[must_use]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct CursorSyncEffects {
    pub set_os_cursor_visible: Option<bool>,
    pub set_os_cursor_icon: Option<CursorIcon>,
    pub request_redraw: bool,
}

/// Pure per-window UI interaction state strictly isolated to ONE independent phone window.
#[derive(Debug)]
pub struct InteractionState {
    window_focused: bool,
    cursor_state: CursorState,
    cursor_inside_window: bool,
    os_cursor_visible: bool,
    os_cursor_icon: CursorIcon,
    sdf_cursor_style: Option<TouchCursorStyle>,
    last_sdf_cursor_phys: Option<(f64, f64)>,
    hover_chrome: HoverChromeAnimation,
    hovering_traffic_lights: bool,
    hovered_nav_button: Option<TopNavButton>,
    pressed_nav_button: Option<(TopNavButton, Instant)>,
    pinned: bool,
    dragging: bool,
    last_sent_move: Option<(i32, i32)>,
    last_sent_move_at: Option<Instant>,
    pending_move: Option<(i32, i32)>,
    has_active_approval: bool,
    is_ai_busy: bool,
    ime_composing: bool,
    scroll: ContinuousScrollState,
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
            sdf_cursor_style: None,
            last_sdf_cursor_phys: None,
            hover_chrome: HoverChromeAnimation::default(),
            hovering_traffic_lights: false,
            hovered_nav_button: None,
            pressed_nav_button: None,
            pinned: false,
            dragging: false,
            last_sent_move: None,
            last_sent_move_at: None,
            pending_move: None,
            has_active_approval: false,
            is_ai_busy: false,
            ime_composing: false,
            scroll: ContinuousScrollState::default(),
            modifiers: Modifiers::default(),
        }
    }
}

impl InteractionState {
    /// Returns the active GPU SDF touch-point cursor to render ONLY when THIS window is focused,
    /// the pointer is inside THIS phone's video viewport, and the OS cursor is hidden.
    pub fn active_sdf_cursor(
        &self,
        cursor_phys: (f64, f64),
        scale_factor: f64,
    ) -> Option<SdfTouchCursor> {
        if !self.window_focused || !self.cursor_inside_window || self.os_cursor_visible {
            return None;
        }
        let style = self.sdf_cursor_style?;
        Some(SdfTouchCursor::from_physical(
            cursor_phys,
            scale_factor,
            style,
        ))
    }

    pub fn hover_chrome(&self) -> &HoverChromeAnimation {
        &self.hover_chrome
    }

    /// Returns whether THIS independent phone window is currently pinned Always-on-Top.
    pub fn is_pinned(&self) -> bool {
        self.pinned
    }

    /// Toggles THIS independent phone window's Always-on-Top pin state and returns the new value.
    pub fn toggle_pinned(&mut self) -> bool {
        self.pinned = !self.pinned;
        self.pinned
    }

    /// Returns the currently hovered top-right navigation button on THIS window, if any.
    pub fn hovered_nav_button(&self) -> Option<TopNavButton> {
        self.hovered_nav_button
    }

    /// Records a crisp transient press highlight on a clicked top-right navigation button.
    pub fn on_nav_button_pressed(&mut self, button: TopNavButton, now: Instant) {
        self.pressed_nav_button = Some((
            button,
            now + StdDuration::from_millis(NAV_BUTTON_PRESS_FLASH_MS),
        ));
    }

    /// Returns the currently flashing pressed nav button if its visual feedback window is active.
    pub fn active_pressed_nav_button(&self, now: Instant) -> Option<TopNavButton> {
        self.pressed_nav_button
            .and_then(|(btn, expires)| (now < expires).then_some(btn))
    }

    /// Clears an expired nav-button press flash. Returns `true` iff visual state changed.
    pub fn prune_expired_nav_press(&mut self, now: Instant) -> bool {
        if let Some((_, expires)) = self.pressed_nav_button
            && now >= expires
        {
            self.pressed_nav_button = None;
            return true;
        }
        false
    }

    /// Earliest `Instant` when a transient interaction timer on THIS window expires
    /// (nav-button press flash, pending coalesced drag `PointerMove` flush, or active continuous
    /// trackpad/wheel timer).
    pub fn next_timer_deadline(&self) -> Option<Instant> {
        let nav_deadline = self.pressed_nav_button.map(|(_, exp)| exp);
        let move_deadline = if self.dragging && self.pending_move.is_some() {
            self.last_sent_move_at
                .map(|t| t + POINTER_MOVE_COALESCE_INTERVAL)
        } else {
            None
        };
        let scroll_deadline = self.scroll.next_deadline();
        [nav_deadline, move_deadline, scroll_deadline]
            .into_iter()
            .flatten()
            .min()
    }

    /// Cancels any active continuous scroll/wheel touch synchronously, returning `Some((device_id,
    /// PointerUp))` if a virtual finger was physically down so it is released BEFORE a new
    /// `PhoneTouch`, focus loss, cursor exit, or window close.
    pub(crate) fn cancel_active_scroll(&mut self) -> Option<(String, HumanInputEvent)> {
        self.scroll.cancel()
    }

    /// Processes a continuous trackpad or discrete mouse-wheel scroll event while not dragging.
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn on_wheel_scroll(
        &mut self,
        tile: &TileLayout,
        cursor_lx: f32,
        cursor_ly: f32,
        delta: MouseScrollDelta,
        scale_factor: f64,
        phase: TouchPhase,
        is_macos_momentum: bool,
        now: Instant,
    ) -> Vec<(String, HumanInputEvent)> {
        if self.dragging {
            return Vec::new();
        }
        self.scroll.on_wheel_event(
            tile,
            cursor_lx,
            cursor_ly,
            delta,
            scale_factor,
            phase,
            is_macos_momentum,
            now,
        )
    }

    /// Advances scheduled continuous scroll timers (60Hz trackpad coalesced flush, smooth wheel
    /// easing steps, settled wheel release, and 250ms stuck-finger safety timeout).
    pub(crate) fn tick_scroll(&mut self, now: Instant) -> Vec<(String, HumanInputEvent)> {
        self.scroll.tick(now)
    }

    /// Finalizes an active left-button touch drag at `(dx, dy)`, returning an optional final
    /// `PointerMove` (when the cursor moved >= 2px since the last sent move and >= 2ms elapsed so
    /// fast flicks are never dropped and Android's `VelocityTracker` never sees a 0ms dt spike)
    /// plus `true` iff `PointerUp` must be emitted.
    pub fn finish_drag(&mut self, dx: i32, dy: i32, now: Instant) -> (Option<(i32, i32)>, bool) {
        if !self.dragging {
            self.last_sent_move = None;
            self.last_sent_move_at = None;
            self.pending_move = None;
            return (None, false);
        }
        self.dragging = false;
        let moved_enough = self
            .last_sent_move
            .is_none_or(|(px, py)| (px - dx).abs() + (py - dy).abs() >= 2);
        let gap_safe = self
            .last_sent_move_at
            .is_none_or(|t| now.saturating_duration_since(t) >= MIN_FINAL_MOVE_GAP);
        let final_move = if moved_enough && gap_safe {
            Some((dx, dy))
        } else {
            None
        };
        self.last_sent_move = None;
        self.last_sent_move_at = None;
        self.pending_move = None;
        (final_move, true)
    }

    /// Marks window focus & pointer-inside state on an incoming left mouse press so an unfocused
    /// first click immediately activates focus-aware cursor feedback without waiting for `Focused(true)`.
    pub fn on_pointer_press_focus(&mut self) {
        self.window_focused = true;
        self.cursor_inside_window = true;
    }

    /// Begins a phone touch drag at `(dx, dy)`, initializing 60Hz `PointerMove` coalescing.
    pub fn begin_drag(&mut self, dx: i32, dy: i32, now: Instant) {
        self.dragging = true;
        self.last_sent_move = Some((dx, dy));
        self.last_sent_move_at = Some(now);
        self.pending_move = None;
    }

    /// Coalesces high-frequency `PointerMove` updates during an active drag to ~60Hz (`16ms`)
    /// while skipping sub-2px micro-jitter. Returns `Some((dx, dy))` when a move should be sent
    /// immediately over WebSocket, or `None` when buffered for the next 16ms tick.
    pub fn on_drag_move(&mut self, dx: i32, dy: i32, now: Instant) -> Option<(i32, i32)> {
        if !self.dragging {
            return None;
        }
        let moved_enough = self
            .last_sent_move
            .is_none_or(|(px, py)| (px - dx).abs() + (py - dy).abs() >= 2);
        if !moved_enough {
            return None;
        }
        let interval_elapsed = self
            .last_sent_move_at
            .is_none_or(|t| now.saturating_duration_since(t) >= POINTER_MOVE_COALESCE_INTERVAL);
        if interval_elapsed {
            self.last_sent_move = Some((dx, dy));
            self.last_sent_move_at = Some(now);
            self.pending_move = None;
            Some((dx, dy))
        } else {
            self.pending_move = Some((dx, dy));
            None
        }
    }

    /// Flushes a buffered coalesced `PointerMove` once its 16ms cadence deadline has elapsed.
    pub fn flush_due_drag_move(&mut self, now: Instant) -> Option<(i32, i32)> {
        if !self.dragging {
            self.pending_move = None;
            return None;
        }
        let pending = self.pending_move?;
        let due = self
            .last_sent_move_at
            .is_none_or(|t| now.saturating_duration_since(t) >= POINTER_MOVE_COALESCE_INTERVAL);
        if !due {
            return None;
        }
        self.pending_move = None;
        let moved_enough = self
            .last_sent_move
            .is_none_or(|(px, py)| (px - pending.0).abs() + (py - pending.1).abs() >= 2);
        if moved_enough {
            self.last_sent_move = Some(pending);
            self.last_sent_move_at = Some(now);
            Some(pending)
        } else {
            None
        }
    }

    /// Clears transient top-right nav hover state on window geometry/DPI changes (`Resized` /
    /// `ScaleFactorChanged`). Returns `true` iff hover state actually changed.
    pub fn on_geometry_changed(&mut self) -> bool {
        self.hovered_nav_button.take().is_some()
    }

    pub fn reset_for_placeholder(&mut self, now: Instant) -> CursorSyncEffects {
        self.dragging = false;
        self.last_sent_move = None;
        self.last_sent_move_at = None;
        self.pending_move = None;
        self.has_active_approval = false;
        self.is_ai_busy = false;
        self.ime_composing = false;
        let _ = self.scroll.cancel();
        self.hover_chrome.reset_hidden(now);
        self.hovering_traffic_lights = false;
        self.hovered_nav_button = None;
        self.pressed_nav_button = None;
        self.pinned = false;
        self.apply_resolved_cursor(ResolvedCursorTarget::os(CursorState::Outside), (0.0, 0.0))
    }

    /// Transitions OS cursor visibility, OS cursor icon, and GPU SDF touch-circle state
    /// strictly on real state changes (never emitting redundant `set_cursor_visible` calls).
    fn apply_resolved_cursor(
        &mut self,
        target: ResolvedCursorTarget,
        cursor_phys: (f64, f64),
    ) -> CursorSyncEffects {
        let mut effects = CursorSyncEffects::default();

        // Fail closed: GPU SDF touch cursor (and OS cursor hiding) is ONLY allowed when THIS window
        // is focused AND the pointer is inside THIS phone's active video viewport.
        let allow_sdf = self.window_focused && self.cursor_inside_window;
        let active_style = if allow_sdf {
            target
                .touch_device_id
                .and_then(|_| target.state.touch_style())
        } else {
            None
        };

        let effective_state = if active_style.is_some() {
            target.state
        } else if target.state.uses_gpu_sdf() {
            CursorState::Outside
        } else {
            target.state
        };
        self.cursor_state = effective_state;

        if let Some(style) = active_style {
            if self.os_cursor_visible {
                self.os_cursor_visible = false;
                effects.set_os_cursor_visible = Some(false);
            }
            let moved = self.last_sdf_cursor_phys.is_none_or(|(px, py)| {
                (px - cursor_phys.0).abs() > 1e-4 || (py - cursor_phys.1).abs() > 1e-4
            });
            let changed = self.sdf_cursor_style != Some(style) || moved;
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
            if self.sdf_cursor_style.is_some() {
                self.sdf_cursor_style = None;
                self.last_sdf_cursor_phys = None;
                effects.request_redraw = true;
            }
        }

        effects
    }

    /// Recomputes cursor presentation against THIS window's `layout` and approval/AI-busy flags.
    fn sync_cursor_for_current_state(
        &mut self,
        layout: &WindowLayout,
        cursor_phys: (f64, f64),
        scale_factor: f64,
    ) -> CursorSyncEffects {
        let Some(tile) = layout.tile.as_ref() else {
            return self.apply_resolved_cursor(
                ResolvedCursorTarget::os(CursorState::Outside),
                cursor_phys,
            );
        };
        if !self.window_focused || !self.cursor_inside_window {
            return self.apply_resolved_cursor(
                ResolvedCursorTarget::os(CursorState::Outside),
                cursor_phys,
            );
        }
        let (lx, ly) = physical_to_logical(cursor_phys.0, cursor_phys.1, scale_factor);
        let dev_id = tile.device_id.as_str();
        let dragging_dev = self.dragging.then_some(dev_id);
        let approval_slice = if self.has_active_approval {
            std::slice::from_ref(&dev_id)
        } else {
            &[]
        };
        let busy_slice = if self.is_ai_busy {
            std::slice::from_ref(&dev_id)
        } else {
            &[]
        };
        let target = resolve_cursor_target_with_context(
            std::slice::from_ref(tile),
            Some(&layout.chrome),
            dragging_dev,
            approval_slice,
            busy_slice,
            lx,
            ly,
        );
        self.apply_resolved_cursor(target, cursor_phys)
    }

    /// Marks THIS window focused and immediately resyncs cursor presentation if pointer is inside.
    fn on_focus_gained(
        &mut self,
        layout: &WindowLayout,
        cursor_phys: (f64, f64),
        scale_factor: f64,
    ) -> CursorSyncEffects {
        self.window_focused = true;
        self.sync_cursor_for_current_state(layout, cursor_phys, scale_factor)
    }

    /// Finalizes any active drag on THIS window, smoothly collapses THIS window's outer hover
    /// chrome, clears transient modifier/trackpad state on focus loss, and immediately restores
    /// `os_cursor_visible = true` and `CursorIcon::Default`.
    fn on_focus_lost(
        &mut self,
        tile: Option<&TileLayout>,
        cursor_phys: (f64, f64),
        scale_factor: f64,
        now: Instant,
    ) -> (Option<(String, HumanInputEvent)>, bool, CursorSyncEffects) {
        let pointer_up = if self.dragging {
            self.dragging = false;
            let _ = self.scroll.cancel();
            tile.map(|t| {
                let (lx, ly) = physical_to_logical(cursor_phys.0, cursor_phys.1, scale_factor);
                let (dx, dy) = map_logical_to_device(t, lx, ly);
                (
                    t.device_id.clone(),
                    HumanInputEvent::PointerUp { x: dx, y: dy },
                )
            })
        } else {
            self.scroll.cancel()
        };
        self.last_sent_move = None;
        self.last_sent_move_at = None;
        self.pending_move = None;
        let had_hover = self.hover_chrome.set_target(false, now)
            || self.hover_chrome.alpha() > 0.001
            || self.hover_chrome.is_animating()
            || self.hovering_traffic_lights
            || self.hovered_nav_button.is_some()
            || self.pressed_nav_button.is_some();
        self.hovering_traffic_lights = false;
        self.hovered_nav_button = None;
        self.pressed_nav_button = None;
        self.modifiers = Modifiers::default();
        self.ime_composing = false;
        self.window_focused = false;
        self.cursor_inside_window = false;
        let effects =
            self.apply_resolved_cursor(ResolvedCursorTarget::os(CursorState::Outside), cursor_phys);
        (pointer_up, had_hover, effects)
    }

    /// Smoothly collapses THIS window's outer hover chrome, immediately restores
    /// `os_cursor_visible = true` + `CursorIcon::Default`, and hides the GPU SDF touch circle.
    fn on_cursor_left(
        &mut self,
        cursor_phys: (f64, f64),
        now: Instant,
    ) -> (bool, CursorSyncEffects) {
        self.cursor_inside_window = false;
        let _ = self.scroll.cancel();
        let had_hover = self.hover_chrome.set_target(false, now)
            || self.hover_chrome.alpha() > 0.001
            || self.hover_chrome.is_animating()
            || self.hovering_traffic_lights
            || self.hovered_nav_button.is_some();
        self.hovering_traffic_lights = false;
        self.hovered_nav_button = None;
        let effects =
            self.apply_resolved_cursor(ResolvedCursorTarget::os(CursorState::Outside), cursor_phys);
        (had_hover, effects)
    }

    /// Immediately restores `os_cursor_visible = true` + `CursorIcon::Default` on window close
    /// or application shutdown.
    fn on_shutdown(&mut self, cursor_phys: (f64, f64)) -> CursorSyncEffects {
        self.window_focused = false;
        self.cursor_inside_window = false;
        self.dragging = false;
        self.last_sent_move = None;
        self.last_sent_move_at = None;
        self.pending_move = None;
        self.hover_chrome.reset_hidden(Instant::now());
        self.hovering_traffic_lights = false;
        self.hovered_nav_button = None;
        self.pressed_nav_button = None;
        self.ime_composing = false;
        let _ = self.scroll.cancel();
        self.apply_resolved_cursor(ResolvedCursorTarget::os(CursorState::Outside), cursor_phys)
    }

    /// Synchronizes THIS window's external outer hover chrome reveal target and traffic-light
    /// hover glyphs against `chrome` and `(cursor_phys, scale_factor)`.
    ///
    /// Returns `true` iff visual hover-chrome state changed and a redraw should be scheduled.
    pub fn sync_hover_chrome(
        &mut self,
        chrome: &OuterChromeLayout,
        cursor_phys: (f64, f64),
        scale_factor: f64,
        now: Instant,
    ) -> bool {
        let active_pointer = self.cursor_inside_window && !self.dragging;
        let (wants_reveal, hover_tl, hover_nav) = if active_pointer {
            let (lx, ly) = physical_to_logical(cursor_phys.0, cursor_phys.1, scale_factor);
            (
                chrome.is_in_reveal_trigger(lx, ly),
                chrome.is_hovering_traffic_lights(lx, ly),
                chrome.hit_test_nav_button(lx, ly),
            )
        } else {
            (false, false, None)
        };

        let chrome_target_changed = self.hover_chrome.set_target(wants_reveal, now);
        let hover_glyph_changed = hover_tl != self.hovering_traffic_lights;
        let hover_nav_changed = hover_nav != self.hovered_nav_button;
        self.hovering_traffic_lights = hover_tl;
        self.hovered_nav_button = hover_nav;

        chrome_target_changed
            || ((hover_glyph_changed || hover_nav_changed)
                && (wants_reveal || self.hover_chrome.alpha() > 0.001))
    }

    /// Atomically updates THIS window's active approval/AI-busy state and resynchronizes OS cursor
    /// visibility & GPU SDF cursor state in a single pass.
    pub fn sync_tile_and_cursor(
        &mut self,
        tile_snap: Option<&TileSnapshot>,
        layout: &WindowLayout,
        cursor_phys: (f64, f64),
        scale_factor: f64,
        now: u64,
    ) -> CursorSyncEffects {
        if let Some(tile) = tile_snap {
            self.has_active_approval = tile
                .pending_approval
                .as_ref()
                .is_some_and(|p| is_pending_approval_active(p, now));
            self.is_ai_busy = matches!(tile.owner, ControlOwner::Ai { .. });
            self.sync_cursor_for_current_state(layout, cursor_phys, scale_factor)
        } else {
            self.dragging = false;
            self.last_sent_move = None;
            self.last_sent_move_at = None;
            self.pending_move = None;
            self.has_active_approval = false;
            self.is_ai_busy = false;
            let _ = self.scroll.cancel();
            self.apply_resolved_cursor(ResolvedCursorTarget::os(CursorState::Outside), cursor_phys)
        }
    }
}

/// Sanitizes committed IME text (Chinese/Japanese/Korean/emoji/Latin) for forwarding via
/// `WsClientMessage::Text`, stripping control/NUL/macOS function-key codepoints.
pub fn sanitize_ime_commit_text(raw: &str) -> Option<String> {
    let clean: String = raw
        .chars()
        .filter(|&c| {
            c != '\0' && (!c.is_control() || c == '\n') && !('\u{F700}'..='\u{F8FF}').contains(&c)
        })
        .collect();
    if clean.is_empty() { None } else { Some(clean) }
}

/// Dispatches UTF-8 text to `device_id` over the mirror WebSocket, surfacing a local
/// `STREAM_DISCONNECTED` error notice (and waking the UI) instead of dropping silently on failure.
pub fn dispatch_text_or_record_error(
    client: &DaemonClientHandle,
    device_id: &str,
    text: String,
    error_message: &str,
) -> bool {
    if client.send_text(device_id, text) {
        true
    } else {
        warn!(
            device = %device_id,
            "text input could not be sent: mirror WebSocket not connected"
        );
        client.record_local_input_error(device_id, "STREAM_DISCONNECTED", error_message, None);
        false
    }
}

/// Dispatches a named key press to `device_id` over the mirror WebSocket, surfacing a local
/// `STREAM_DISCONNECTED` error notice (and waking the UI) instead of dropping silently on failure.
pub fn dispatch_key_or_record_error(
    client: &DaemonClientHandle,
    device_id: &str,
    key: &str,
) -> bool {
    if client.send_input(
        device_id,
        HumanInputEvent::KeyPress {
            key: key.to_string(),
        },
    ) {
        true
    } else {
        warn!(
            device = %device_id,
            key,
            "key press could not be sent: mirror WebSocket not connected"
        );
        client.record_local_input_error(
            device_id,
            "STREAM_DISCONNECTED",
            "Device mirror stream is not ready for key input",
            None,
        );
        false
    }
}

/// Handles a host clipboard read result for `Cmd/Ctrl + V`, forwarding text over the mirror
/// WebSocket or surfacing a concise local toast error when the clipboard is empty/unreadable or
/// the device stream is disconnected.
pub fn dispatch_clipboard_paste_result(
    client: &DaemonClientHandle,
    device_id: &str,
    clipboard_result: Result<String, ClipboardReadError>,
) -> bool {
    match clipboard_result {
        Ok(text) => dispatch_text_or_record_error(
            client,
            device_id,
            text,
            "Device mirror stream is not ready for paste",
        ),
        Err(err) => {
            let (code, message) = err.toast_notice();
            warn!(
                device = %device_id,
                code,
                "clipboard paste aborted: host clipboard did not yield text"
            );
            client.record_local_input_error(device_id, code, message, None);
            false
        }
    }
}

pub fn run_native_window(rt: tokio::runtime::Handle, cfg: DesktopAppConfig) -> Result<(), String> {
    let event_loop = EventLoop::<UserWakeEvent>::with_user_event()
        .build()
        .map_err(|e| format!("failed to create winit event loop: {e}"))?;
    // Explicitly suspend on Wait when idle so static screens perform zero redraws (<1% CPU).
    event_loop.set_control_flow(ControlFlow::Wait);
    let proxy = event_loop.create_proxy();

    // Coalesce concurrent wakeups from multiple device workers into a single UserWakeEvent::Redraw
    // so multi-device 60fps streams never flood CFRunLoop / the winit event queue.
    let wake_pending = Arc::new(AtomicBool::new(false));
    let wake_flag = Arc::clone(&wake_pending);
    let wake = Arc::new(move || {
        if !wake_flag.swap(true, Ordering::AcqRel) {
            let _ = proxy.send_event(UserWakeEvent::Redraw);
        }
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

    let mut app = MirrorApp {
        windows: HashMap::new(),
        gpu: None,
        rt,
        client,
        wake_pending,
        title: resolve_window_title(&cfg.window_title),
        window_order: Vec::new(),
        user_dismissed_devices: HashSet::new(),
        cleaned_up: false,
    };

    event_loop
        .run_app(&mut app)
        .map_err(|e| format!("winit event loop error: {e}"))?;

    app.ensure_cleanup();
    Ok(())
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct WindowRenderSignature {
    device_id: Option<String>,
    frame_generation: u64,
    owner: ControlOwner,
    reconnecting: bool,
    pending_approval_id: Option<Uuid>,
    input_error_received_at_ms: Option<u64>,
    daemon_connected: bool,
}

impl WindowRenderSignature {
    fn from_state(
        device_id: Option<&str>,
        snap: Option<&TileSnapshot>,
        daemon_connected: bool,
        now: u64,
    ) -> Self {
        match snap {
            Some(t) => Self {
                device_id: Some(t.descriptor.id.clone()),
                frame_generation: t.frame_generation,
                owner: t.owner.clone(),
                reconnecting: t.reconnecting,
                pending_approval_id: t
                    .pending_approval
                    .as_ref()
                    .filter(|p| is_pending_approval_active(p, now))
                    .map(|p| p.pending_id),
                input_error_received_at_ms: t
                    .last_input_error
                    .as_ref()
                    .filter(|e| is_input_error_active(e, now))
                    .map(|e| e.received_at_ms),
                daemon_connected,
            },
            None => Self {
                device_id: device_id.map(str::to_string),
                frame_generation: 0,
                owner: ControlOwner::Idle,
                reconnecting: false,
                pending_approval_id: None,
                input_error_received_at_ms: None,
                daemon_connected,
            },
        }
    }
}

/// One independent floating phone window (or 0-device waiting placeholder) with its OWN
/// `winit::Window`, [`SurfaceRenderer`], [`WindowLayout`], and [`InteractionState`].
struct PhoneWindow {
    // Field order matters: drop `surface_renderer` BEFORE `window` so `wgpu::Surface`
    // is released cleanly before the OS window handle!
    surface_renderer: SurfaceRenderer,
    window: Arc<Window>,
    device_id: Option<String>,
    layout: WindowLayout,
    input: InteractionState,
    cursor_phys: (f64, f64),
    scale_factor: f64,
    last_device_dims: Option<(u32, u32)>,
    last_logical_rect: Rect,
    last_rendered_sig: Option<WindowRenderSignature>,
    optimistically_cleared_approval: Option<Uuid>,
    /// Active `(received_at_ms, expires_at_ms)` window for smooth toast fade-in / fade-out.
    active_input_error_window: Option<(u64, u64)>,
    /// Last clicked logical `(x, y)` inside `screen_rect` for anchoring the OS IME candidate bar.
    last_ime_click_logical: Option<(f32, f32)>,
    needs_redraw: bool,
    redraw_in_flight: bool,
}

impl PhoneWindow {
    fn effective_snapshot(&mut self, snap: Option<&TileSnapshot>) -> Option<TileSnapshot> {
        let mut s = snap?.clone();
        if let Some(cleared) = self.optimistically_cleared_approval {
            if s.pending_approval
                .as_ref()
                .is_some_and(|p| p.pending_id == cleared)
            {
                s.pending_approval = None;
            } else {
                self.optimistically_cleared_approval = None;
            }
        }
        Some(s)
    }

    fn fallback_spec(&self) -> Option<TileSpec> {
        self.layout.tile.as_ref().map(|t| TileSpec {
            device_id: t.device_id.clone(),
            device_width: t.device_width,
            device_height: t.device_height,
            platform: t.platform,
            is_desktop: t.is_desktop,
            display_corner_radii_px: t.display_corner_radii_px,
        })
    }

    fn logical_viewport(&self) -> (f32, f32, f64) {
        let sf = sanitize_scale_factor(self.scale_factor);
        let size = self.window.inner_size();
        (
            (size.width as f64 / sf) as f32,
            (size.height as f64 / sf) as f32,
            sf,
        )
    }

    fn monitor_logical_size(&self) -> (f32, f32) {
        if let Some(mon) = self
            .window
            .current_monitor()
            .or_else(|| self.window.primary_monitor())
        {
            let sf = sanitize_scale_factor(mon.scale_factor());
            let sz = mon.size();
            return (
                (sz.width as f64 / sf) as f32,
                (sz.height as f64 / sf) as f32,
            );
        }
        (1440.0, 900.0)
    }

    fn request_redraw_if_visible(&mut self) {
        if self.redraw_in_flight {
            return;
        }
        let sz = self.window.inner_size();
        if !should_skip_redraw(sz.width, sz.height) {
            self.redraw_in_flight = true;
            self.window.request_redraw();
        }
    }

    fn apply_os_cursor_effects(&self, effects: CursorSyncEffects) {
        // Apply icon BEFORE revealing cursor so macOS/X11/Wayland never flash a stale icon.
        if let Some(icon) = effects.set_os_cursor_icon {
            self.window.set_cursor(Cursor::Icon(icon));
        }
        if let Some(visible) = effects.set_os_cursor_visible {
            self.window.set_cursor_visible(visible);
        }
    }

    fn apply_cursor_effects(&mut self, effects: CursorSyncEffects) {
        self.apply_os_cursor_effects(effects);
        if effects.request_redraw {
            self.needs_redraw = true;
        }
    }

    fn update_ime_cursor_area(&self) {
        let (x, y, w, h) = compute_ime_cursor_area(&self.layout, self.last_ime_click_logical);
        self.window
            .set_ime_cursor_area(LogicalPosition::new(x, y), LogicalSize::new(w, h));
    }

    fn resize_to_ideal(&mut self, gpu: &GpuContext, spec: Option<&TileSpec>) {
        let (mon_w, mon_h) = self.monitor_logical_size();
        let (ideal_w, ideal_h) = compute_ideal_window_size(spec, mon_w, mon_h);
        if let Some(new_sz) = self
            .window
            .request_inner_size(LogicalSize::new(ideal_w as f64, ideal_h as f64))
            && !should_skip_redraw(new_sz.width, new_sz.height)
        {
            self.surface_renderer
                .resize(gpu, new_sz.width, new_sz.height);
        }
        let (vw, vh, _) = self.logical_viewport();
        self.layout = compute_window_layout(vw, vh, spec);
        let _ = self.input.on_geometry_changed();
        self.last_logical_rect.w = ideal_w;
        self.last_logical_rect.h = ideal_h;
        self.update_ime_cursor_area();
        self.needs_redraw = true;
    }

    fn current_logical_rect(&self) -> Rect {
        let sf = sanitize_scale_factor(self.scale_factor);
        let sz = self.window.inner_size();
        let w = if sz.width > 0 {
            (sz.width as f64 / sf) as f32
        } else {
            self.last_logical_rect.w
        };
        let h = if sz.height > 0 {
            (sz.height as f64 / sf) as f32
        } else {
            self.last_logical_rect.h
        };
        if let Ok(pos) = self.window.outer_position() {
            Rect {
                x: (pos.x as f64 / sf) as f32,
                y: (pos.y as f64 / sf) as f32,
                w,
                h,
            }
        } else {
            Rect {
                x: self.last_logical_rect.x,
                y: self.last_logical_rect.y,
                w,
                h,
            }
        }
    }
}

struct MirrorApp {
    // Field order matters: drop ALL per-window `PhoneWindow` (`wgpu::Surface` + textures)
    // BEFORE dropping shared `GpuContext` (`wgpu::Device` + `wgpu::Instance`)!
    windows: HashMap<WindowId, PhoneWindow>,
    gpu: Option<GpuContext>,
    rt: tokio::runtime::Handle,
    client: DaemonClientHandle,
    wake_pending: Arc<AtomicBool>,
    title: String,
    window_order: Vec<WindowId>,
    user_dismissed_devices: HashSet<String>,
    cleaned_up: bool,
}

impl MirrorApp {
    fn build_spec(tile: &TileSnapshot) -> TileSpec {
        let raw_w = tile
            .latest_frame
            .as_ref()
            .map(|f| f.width)
            .filter(|&w| w > 0)
            .unwrap_or(tile.descriptor.width);
        let raw_h = tile
            .latest_frame
            .as_ref()
            .map(|f| f.height)
            .filter(|&h| h > 0)
            .unwrap_or(tile.descriptor.height);
        let (device_width, device_height) = if raw_w > 0 && raw_h > 0 {
            (raw_w, raw_h)
        } else if tile.is_desktop() {
            (1440, 900)
        } else {
            (1170, 2532)
        };
        TileSpec {
            device_id: tile.descriptor.id.clone(),
            device_width,
            device_height,
            platform: Some(tile.descriptor.platform),
            is_desktop: tile.is_desktop(),
            display_corner_radii_px: tile.descriptor.display_corner_radii_px,
        }
    }

    fn monitor_info(monitor: Option<&MonitorHandle>) -> (f32, f32, f32, f32, f64, i32, i32) {
        if let Some(m) = monitor {
            let sf = sanitize_scale_factor(m.scale_factor());
            let pos = m.position();
            let sz = m.size();
            return (
                (pos.x as f64 / sf) as f32,
                (pos.y as f64 / sf) as f32,
                (sz.width as f64 / sf) as f32,
                (sz.height as f64 / sf) as f32,
                sf,
                pos.x,
                pos.y,
            );
        }
        (0.0, 0.0, 1440.0, 900.0, 1.0, 0, 0)
    }

    fn primary_or_active_monitor(&self, event_loop: &ActiveEventLoop) -> Option<MonitorHandle> {
        self.window_order
            .first()
            .and_then(|wid| self.windows.get(wid))
            .and_then(|pw| pw.window.current_monitor())
            .or_else(|| event_loop.primary_monitor())
    }

    fn collect_open_window_rects(&self) -> Vec<Rect> {
        self.window_order
            .iter()
            .filter_map(|wid| self.windows.get(wid))
            .map(PhoneWindow::current_logical_rect)
            .collect()
    }

    fn spawn_independent_window(
        &mut self,
        event_loop: &ActiveEventLoop,
        spec: Option<&TileSpec>,
    ) -> Result<WindowId, String> {
        let monitor = self.primary_or_active_monitor(event_loop);
        let (mon_lx, mon_ly, mon_lw, mon_lh, mon_sf, mon_phys_x, mon_phys_y) =
            Self::monitor_info(monitor.as_ref());

        let (ideal_w, ideal_h) = compute_ideal_window_size(spec, mon_lw, mon_lh);
        let planner = WindowPlacementPlanner::for_monitor(mon_lx, mon_ly, mon_lw, mon_lh);
        let existing_rects = self.collect_open_window_rects();
        let placement = planner.plan_next(ideal_w, ideal_h, &existing_rects);

        #[allow(unused_mut)]
        let mut attrs = WindowAttributes::default()
            .with_title(self.title.clone())
            .with_inner_size(LogicalSize::new(ideal_w as f64, ideal_h as f64))
            .with_min_inner_size(LogicalSize::new(220.0_f64, 280.0_f64))
            .with_decorations(false)
            .with_transparent(true)
            .with_resizable(false);

        #[cfg(target_os = "macos")]
        {
            // Disable NSWindow rectangular shadow on transparent frameless phone windows so macOS
            // WindowServer never draws a ghost rectangular box around the invisible 36pt top
            // hover-hit strip when a phone window is clicked/focused, and explicitly enable
            // acceptsFirstMouse so clicking an unfocused floating phone window or top-bar button
            // delivers the first click immediately instead of swallowing it for focus activation!
            attrs = attrs.with_has_shadow(false).with_accepts_first_mouse(true);
        }
        #[cfg(target_os = "linux")]
        {
            attrs = attrs.with_name(APP_DISPLAY_NAME, APP_DISPLAY_NAME);
        }
        #[cfg(target_os = "windows")]
        {
            attrs = attrs.with_class_name(APP_DISPLAY_NAME);
        }

        let win = event_loop
            .create_window(attrs)
            .map_err(|e| format!("failed to create window: {e}"))?;

        let phys_x = mon_phys_x + ((placement.x - mon_lx) as f64 * mon_sf).round() as i32;
        let phys_y = mon_phys_y + ((placement.y - mon_ly) as f64 * mon_sf).round() as i32;
        win.set_outer_position(PhysicalPosition::new(phys_x, phys_y));
        // Enable native OS IME composition (Chinese/Japanese/Korean/accented text) on every mirror
        // window so `WindowEvent::Ime(Ime::Commit(text))` forwards committed Unicode cleanly.
        win.set_ime_allowed(true);

        let win = Arc::new(win);
        let wid = win.id();
        let scale_factor = sanitize_scale_factor(win.scale_factor());

        let surface_renderer = match &mut self.gpu {
            Some(ctx) => ctx.create_surface_renderer(Arc::clone(&win))?,
            None => {
                let (ctx, renderer) = GpuContext::new_for_window(Arc::clone(&win))?;
                info!(
                    adapter = %ctx.adapter_name(),
                    scale_factor,
                    "shared wgpu GpuContext ready for independent phone windows"
                );
                self.gpu = Some(ctx);
                renderer
            }
        };

        let sz = win.inner_size();
        let vw = if sz.width > 0 {
            (sz.width as f64 / scale_factor) as f32
        } else {
            ideal_w
        };
        let vh = if sz.height > 0 {
            (sz.height as f64 / scale_factor) as f32
        } else {
            ideal_h
        };

        let layout = compute_window_layout(vw, vh, spec);
        let input = InteractionState {
            window_focused: win.has_focus(),
            ..Default::default()
        };

        let phone_window = PhoneWindow {
            surface_renderer,
            window: win,
            device_id: spec.map(|s| s.device_id.clone()),
            layout,
            input,
            cursor_phys: (0.0, 0.0),
            scale_factor,
            last_device_dims: spec.map(|s| (s.device_width, s.device_height)),
            last_logical_rect: placement.rect(ideal_w, ideal_h),
            last_rendered_sig: None,
            optimistically_cleared_approval: None,
            active_input_error_window: None,
            last_ime_click_logical: None,
            needs_redraw: true,
            redraw_in_flight: false,
        };
        phone_window.update_ime_cursor_area();
        self.windows.insert(wid, phone_window);
        self.window_order.push(wid);
        info!(
            ?wid,
            device_id = ?spec.map(|s| s.device_id.as_str()),
            x = placement.x,
            y = placement.y,
            w = ideal_w,
            h = ideal_h,
            open_windows = self.windows.len(),
            "spawned independent mgo floating window"
        );
        Ok(wid)
    }

    /// Synchronizes independent phone windows with live connected devices from `mgo-daemon`:
    /// - Binds waiting placeholder seamlessly to Phone 1
    /// - Spawns fresh independent staggered windows for Phone 2..=15
    /// - Resizes any phone window whose stream resolution/orientation changed
    /// - Closes ONLY physically unplugged phone windows (or transitions cleanly back to 1 waiting
    ///   placeholder window if ALL phones were unplugged)
    /// - Requests redraw ONLY on windows whose visual state actually changed!
    fn reconcile_devices(&mut self, event_loop: &ActiveEventLoop) {
        let now = now_ms();
        let _ = self.client.prune_expired_approvals(now);
        let _ = self.client.prune_expired_input_errors(now);
        let snapshots = self.client.snapshots();
        let daemon_connected = self.client.daemon_connected();

        // Forget any UI-tracked dismissal once `client` has cleared it after physical unplug.
        {
            let store = self.client.store.lock().expect("tile store lock");
            self.user_dismissed_devices
                .retain(|id| store.is_user_dismissed(id));
        }

        let live_ids: Vec<&str> = snapshots.iter().map(|s| s.descriptor.id.as_str()).collect();
        let open_pairs: Vec<(WindowId, Option<&str>)> = self
            .window_order
            .iter()
            .filter_map(|&wid| {
                self.windows
                    .get(&wid)
                    .map(|pw| (wid, pw.device_id.as_deref()))
            })
            .collect();

        let plan = plan_device_reconciliation(&open_pairs, &live_ids, &self.user_dismissed_devices);

        // 1. Seamlessly bind waiting placeholder -> Phone 1 (zero extra flashing window!).
        if let Some((wid, dev_id)) = plan.bind_placeholder
            && let Some(snap) = snapshots.iter().find(|s| s.descriptor.id == dev_id)
        {
            let spec = Self::build_spec(snap);
            if let (Some(pw), Some(gpu)) = (self.windows.get_mut(&wid), self.gpu.as_ref()) {
                pw.device_id = Some(dev_id.clone());
                pw.surface_renderer.clear_video_texture();
                pw.last_device_dims = Some((spec.device_width, spec.device_height));
                pw.optimistically_cleared_approval = None;
                pw.active_input_error_window = None;
                pw.last_ime_click_logical = None;
                pw.resize_to_ideal(gpu, Some(&spec));
                pw.last_rendered_sig = None;
                pw.needs_redraw = true;
                info!(?wid, device_id = %dev_id, "bound waiting placeholder window to first phone");
            }
        }

        // 2. Spawn fresh independent floating windows for Phone 2..=15 BEFORE closing unplugged
        //    windows so the open window count never momentarily drops to 0.
        for dev_id in plan.spawn_devices {
            if let Some(snap) = snapshots.iter().find(|s| s.descriptor.id == dev_id) {
                let spec = Self::build_spec(snap);
                if let Err(err) = self.spawn_independent_window(event_loop, Some(&spec)) {
                    error!(device_id = %dev_id, error = %err, "failed to spawn independent phone window");
                }
            }
        }

        // 3. If ALL phones were physically unplugged, smoothly transition the designated window
        //    back into the 1 waiting placeholder window (never crash, never exit!).
        if let Some(wid) = plan.reset_to_placeholder
            && let (Some(pw), Some(gpu)) = (self.windows.get_mut(&wid), self.gpu.as_ref())
        {
            let prev = pw.device_id.take();
            if let Some((dev_id, up_ev)) = pw.input.cancel_active_scroll() {
                let _ = self.client.send_input(&dev_id, up_ev);
            }
            pw.surface_renderer.clear_video_texture();
            pw.last_device_dims = None;
            pw.optimistically_cleared_approval = None;
            pw.active_input_error_window = None;
            pw.last_ime_click_logical = None;
            let effects = pw.input.reset_for_placeholder(Instant::now());
            pw.window.set_window_level(WindowLevel::Normal);
            pw.apply_cursor_effects(effects);
            pw.resize_to_ideal(gpu, None);
            pw.last_rendered_sig = None;
            info!(?wid, previous_device = ?prev, "all phones unplugged; transitioned window back to waiting placeholder");
        }

        // 4. Close ONLY unplugged phone windows (leaving all remaining phone windows untouched).
        for wid in plan.close_windows {
            if let Some(mut pw) = self.windows.remove(&wid) {
                if let Some((dev_id, up_ev)) = pw.input.cancel_active_scroll() {
                    let _ = self.client.send_input(&dev_id, up_ev);
                }
                let effects = pw.input.on_shutdown(pw.cursor_phys);
                pw.apply_os_cursor_effects(effects);
                info!(?wid, device_id = ?pw.device_id, "closed unplugged phone window");
            }
            self.window_order.retain(|id| *id != wid);
        }

        // 5. Resize any existing phone window whose aspect ratio / orientation changed, sync
        //    per-window cursor/approval/AI-busy state, and schedule redraws ONLY where needed.
        let ordered_ids = self.window_order.clone();
        for wid in ordered_ids {
            let Some(pw) = self.windows.get_mut(&wid) else {
                continue;
            };
            let raw_snap = pw
                .device_id
                .as_deref()
                .and_then(|id| snapshots.iter().find(|s| s.descriptor.id == id));
            let snap_owned = pw.effective_snapshot(raw_snap);
            let snap = snap_owned.as_ref();

            if let Some(tile) = snap {
                let spec = Self::build_spec(tile);
                let dims = (spec.device_width, spec.device_height);
                if pw.last_device_dims != Some(dims) {
                    pw.last_device_dims = Some(dims);
                    if let Some(gpu) = self.gpu.as_ref() {
                        pw.resize_to_ideal(gpu, Some(&spec));
                    }
                } else if pw
                    .layout
                    .tile
                    .as_ref()
                    .and_then(|t| t.display_corner_radii_px)
                    != spec.display_corner_radii_px
                {
                    let (vw, vh, _) = pw.logical_viewport();
                    pw.layout = compute_window_layout(vw, vh, Some(&spec));
                    pw.needs_redraw = true;
                }
            }

            let (_, _, sf) = pw.logical_viewport();
            let effects = pw
                .input
                .sync_tile_and_cursor(snap, &pw.layout, pw.cursor_phys, sf, now);
            pw.apply_os_cursor_effects(effects);

            pw.active_input_error_window = snap
                .and_then(|s| s.last_input_error.as_ref())
                .filter(|e| is_input_error_active(e, now))
                .map(|e| (e.received_at_ms, e.expires_at_ms));

            let sig = WindowRenderSignature::from_state(
                pw.device_id.as_deref(),
                snap,
                daemon_connected,
                now,
            );
            let dirty = pw.needs_redraw
                || effects.request_redraw
                || pw.input.hover_chrome.is_animating()
                || pw.last_rendered_sig.as_ref() != Some(&sig);
            if dirty {
                pw.needs_redraw = true;
            }
        }
    }

    /// Closes ONLY `window_id` on user action (Red traffic light, OS CloseRequested, or `Cmd+W`).
    /// Detaches ONLY that phone's session, suppresses hotplug reopen while still plugged in,
    /// leaves all other phone windows alive, and exits cleanly when the LAST window closes.
    fn close_single_window(&mut self, event_loop: &ActiveEventLoop, window_id: WindowId) {
        if let Some(mut pw) = self.windows.remove(&window_id) {
            if let Some((dev_id, up_ev)) = pw.input.cancel_active_scroll() {
                let _ = self.client.send_input(&dev_id, up_ev);
            }
            if pw.input.dragging
                && let Some(tile) = pw.layout.tile.as_ref()
            {
                let (_, _, sf) = pw.logical_viewport();
                let (lx, ly) = physical_to_logical(pw.cursor_phys.0, pw.cursor_phys.1, sf);
                let (dx, dy) = map_logical_to_device(tile, lx, ly);
                let _ = self
                    .client
                    .send_input(&tile.device_id, HumanInputEvent::PointerUp { x: dx, y: dy });
            }
            let effects = pw.input.on_shutdown(pw.cursor_phys);
            pw.apply_os_cursor_effects(effects);
            if let Some(dev_id) = pw.device_id.take() {
                self.user_dismissed_devices.insert(dev_id.clone());
                self.client.dismiss_device(&dev_id);
                info!(?window_id, device_id = %dev_id, remaining = self.windows.len(), "user closed independent phone window");
            } else {
                info!(
                    ?window_id,
                    remaining = self.windows.len(),
                    "user closed waiting placeholder window"
                );
            }
        }
        self.window_order.retain(|id| *id != window_id);

        if self.windows.is_empty() {
            self.ensure_cleanup();
            event_loop.exit();
        }
    }

    fn handle_pointer_button(
        &mut self,
        event_loop: &ActiveEventLoop,
        window_id: WindowId,
        state: ElementState,
    ) {
        let now = now_ms();
        let now_inst = Instant::now();
        let device_id_opt = self
            .windows
            .get(&window_id)
            .and_then(|pw| pw.device_id.clone());
        let raw_tile_snap = device_id_opt
            .as_deref()
            .and_then(|id| self.client.snapshot_for(id, now));
        let Some(pw) = self.windows.get_mut(&window_id) else {
            return;
        };

        let (_, _, sf) = pw.logical_viewport();
        let (lx, ly) = physical_to_logical(pw.cursor_phys.0, pw.cursor_phys.1, sf);
        let tile_snap_owned = pw.effective_snapshot(raw_tile_snap.as_ref());
        let tile_snap = tile_snap_owned.as_ref();

        match state {
            ElementState::Pressed => {
                // First-click on an unfocused floating window immediately marks focus & inside
                // state so cursor feedback and top-bar/screen hit-testing act on the very first click.
                pw.input.on_pointer_press_focus();
                if let Some((scroll_dev, up_ev)) = pw.input.cancel_active_scroll() {
                    // Close any active trackpad/wheel touch synchronously BEFORE routing the new
                    // click so the virtual finger is cleanly lifted first.
                    let _ = self.client.send_input(&scroll_dev, up_ev);
                }
                let outcome = route_pointer_press(
                    tile_snap,
                    &pw.layout,
                    pw.input.hover_chrome.alpha(),
                    pw.cursor_phys,
                    sf,
                    now,
                );
                match outcome {
                    PointerPressOutcome::CloseWindow => {
                        self.close_single_window(event_loop, window_id);
                    }
                    PointerPressOutcome::MinimizeWindow => {
                        pw.input.hover_chrome.reset_hidden(now_inst);
                        pw.input.hovering_traffic_lights = false;
                        pw.input.hovered_nav_button = None;
                        pw.input.pressed_nav_button = None;
                        pw.window.set_minimized(true);
                        pw.needs_redraw = true;
                    }
                    PointerPressOutcome::TogglePin => {
                        let pinned = pw.input.toggle_pinned();
                        let _ = pw.input.sync_hover_chrome(
                            &pw.layout.chrome,
                            pw.cursor_phys,
                            sf,
                            now_inst,
                        );
                        pw.window.set_window_level(if pinned {
                            WindowLevel::AlwaysOnTop
                        } else {
                            WindowLevel::Normal
                        });
                        pw.needs_redraw = true;
                    }
                    PointerPressOutcome::NavButton { device_id, button } => {
                        pw.input.on_nav_button_pressed(button, now_inst);
                        let _ = pw.input.sync_hover_chrome(
                            &pw.layout.chrome,
                            pw.cursor_phys,
                            sf,
                            now_inst,
                        );
                        if !self.client.send_input(
                            &device_id,
                            HumanInputEvent::KeyPress {
                                key: button.action_key().to_string(),
                            },
                        ) {
                            warn!(
                                device = %device_id,
                                key = button.action_key(),
                                "nav button click could not be sent: mirror WebSocket not connected"
                            );
                            self.client.record_local_input_error(
                                &device_id,
                                "STREAM_DISCONNECTED",
                                "Device mirror stream is not ready for input",
                                None,
                            );
                            pw.active_input_error_window =
                                Some((now, now.saturating_add(crate::client::INPUT_ERROR_TTL_MS)));
                        }
                        pw.needs_redraw = true;
                    }
                    PointerPressOutcome::Ignore => {}
                    PointerPressOutcome::DragWindow => {
                        let _ = pw.window.drag_window();
                    }
                    PointerPressOutcome::Approval(approval_outcome) => {
                        match approval_outcome {
                            ApprovalClickOutcome::Approve {
                                device_id,
                                approval_id,
                            } => {
                                self.client.approve_pending(&device_id, approval_id);
                                pw.optimistically_cleared_approval = Some(approval_id);
                            }
                            ApprovalClickOutcome::Dismiss {
                                device_id,
                                approval_id,
                            } => {
                                self.client.dismiss_pending(&device_id, approval_id);
                                pw.optimistically_cleared_approval = None;
                            }
                            ApprovalClickOutcome::Consumed { .. } => {}
                        }
                        let updated_raw = pw
                            .device_id
                            .as_deref()
                            .and_then(|id| self.client.snapshot_for(id, now));
                        let updated_owned = pw.effective_snapshot(updated_raw.as_ref());
                        let effects = pw.input.sync_tile_and_cursor(
                            updated_owned.as_ref(),
                            &pw.layout,
                            pw.cursor_phys,
                            sf,
                            now,
                        );
                        pw.needs_redraw = true;
                        pw.apply_cursor_effects(effects);
                    }
                    PointerPressOutcome::PhoneTouch {
                        device_id,
                        device_x,
                        device_y,
                    } => {
                        pw.last_ime_click_logical = Some((lx, ly));
                        pw.update_ime_cursor_area();
                        pw.input.begin_drag(device_x, device_y, now_inst);
                        let effects = pw.input.sync_tile_and_cursor(
                            tile_snap,
                            &pw.layout,
                            pw.cursor_phys,
                            sf,
                            now,
                        );
                        pw.apply_cursor_effects(effects);
                        if !self.client.send_input(
                            &device_id,
                            HumanInputEvent::PointerDown {
                                x: device_x,
                                y: device_y,
                            },
                        ) {
                            warn!(
                                device = %device_id,
                                "pointer_down could not be sent: mirror WebSocket not connected"
                            );
                            self.client.record_local_input_error(
                                &device_id,
                                "STREAM_DISCONNECTED",
                                "Device mirror stream is not ready for touch input",
                                None,
                            );
                            pw.active_input_error_window =
                                Some((now, now.saturating_add(crate::client::INPUT_ERROR_TTL_MS)));
                        }
                        pw.needs_redraw = true;
                    }
                }
            }
            ElementState::Released => {
                if let Some(tile) = pw.layout.tile.as_ref() {
                    let (dx, dy) = map_logical_to_device(tile, lx, ly);
                    let (final_move, was_dragging) = pw.input.finish_drag(dx, dy, now_inst);
                    if was_dragging {
                        if let Some((mx, my)) = final_move {
                            let _ = self.client.send_input(
                                &tile.device_id,
                                HumanInputEvent::PointerMove { x: mx, y: my },
                            );
                        }
                        let _ = self.client.send_input(
                            &tile.device_id,
                            HumanInputEvent::PointerUp { x: dx, y: dy },
                        );
                    }
                } else {
                    let _ = pw.input.finish_drag(0, 0, now_inst);
                }
                let effects =
                    pw.input
                        .sync_tile_and_cursor(tile_snap, &pw.layout, pw.cursor_phys, sf, now);
                pw.apply_cursor_effects(effects);
            }
        }
    }

    fn handle_pointer_move(&mut self, window_id: WindowId, phys_x: f64, phys_y: f64) {
        let now_inst = Instant::now();
        let Some(pw) = self.windows.get_mut(&window_id) else {
            return;
        };

        pw.cursor_phys = (phys_x, phys_y);
        pw.input.cursor_inside_window = true;
        if !pw.input.window_focused && pw.window.has_focus() {
            pw.input.window_focused = true;
        }
        let (_, _, sf) = pw.logical_viewport();
        let (lx, ly) = physical_to_logical(phys_x, phys_y, sf);

        // Reveal ONLY THIS window's single bloom-on-hover obsidian frame when hovering
        // THIS window's top 36pt header strip (`y < 36.0`, strictly above `screen_rect`)!
        if pw
            .input
            .sync_hover_chrome(&pw.layout.chrome, pw.cursor_phys, sf, now_inst)
        {
            pw.needs_redraw = true;
        }

        // Lock-free, zero-allocation 120Hz cursor sync using THIS window's already-synced
        // approval & AI-busy flags (never locks TileStore or clones snapshots on mouse move!).
        let effects = pw
            .input
            .sync_cursor_for_current_state(&pw.layout, pw.cursor_phys, sf);
        pw.apply_cursor_effects(effects);

        if pw.input.dragging
            && let Some(tile) = pw.layout.tile.as_ref()
        {
            let (dx, dy) = map_logical_to_device(tile, lx, ly);
            if let Some((send_x, send_y)) = pw.input.on_drag_move(dx, dy, now_inst) {
                let _ = self.client.send_input(
                    &tile.device_id,
                    HumanInputEvent::PointerMove {
                        x: send_x,
                        y: send_y,
                    },
                );
            }
        }
    }

    fn handle_mouse_wheel(
        &mut self,
        window_id: WindowId,
        delta: MouseScrollDelta,
        phase: TouchPhase,
    ) {
        let is_macos_momentum = current_scroll_event_is_macos_momentum();
        let now_inst = Instant::now();
        let events = {
            let Some(pw) = self.windows.get_mut(&window_id) else {
                return;
            };
            if pw.input.dragging {
                return;
            }
            let Some(tile) = pw.layout.tile.as_ref() else {
                return;
            };
            let (_, _, sf) = pw.logical_viewport();
            let (lx, ly) = physical_to_logical(pw.cursor_phys.0, pw.cursor_phys.1, sf);
            pw.input
                .on_wheel_scroll(tile, lx, ly, delta, sf, phase, is_macos_momentum, now_inst)
        };
        let mut reported_disconnect = false;
        for (device_id, ev) in events {
            let is_down = matches!(ev, HumanInputEvent::PointerDown { .. });
            if !self.client.send_input(&device_id, ev) && is_down && !reported_disconnect {
                reported_disconnect = true;
                warn!(
                    device = %device_id,
                    "scroll pointer_down could not be sent: mirror WebSocket not connected"
                );
                self.client.record_local_input_error(
                    &device_id,
                    "STREAM_DISCONNECTED",
                    "Device mirror stream is not ready for touch input",
                    None,
                );
                if let Some(pw) = self.windows.get_mut(&window_id) {
                    let now = now_ms();
                    pw.active_input_error_window =
                        Some((now, now.saturating_add(crate::client::INPUT_ERROR_TTL_MS)));
                    pw.needs_redraw = true;
                }
            }
        }
    }

    fn handle_ime(&mut self, window_id: WindowId, ime: Ime) {
        let Some(pw) = self.windows.get_mut(&window_id) else {
            return;
        };
        match ime {
            Ime::Enabled => {
                pw.update_ime_cursor_area();
            }
            Ime::Preedit(text, _) => {
                pw.input.ime_composing = !text.is_empty();
            }
            Ime::Commit(text) => {
                pw.input.ime_composing = false;
                if let Some(device_id) = pw.device_id.as_deref()
                    && let Some(clean) = sanitize_ime_commit_text(&text)
                    && !dispatch_text_or_record_error(
                        &self.client,
                        device_id,
                        clean,
                        "Device mirror stream is not ready for text input",
                    )
                {
                    let now = now_ms();
                    pw.active_input_error_window =
                        Some((now, now.saturating_add(crate::client::INPUT_ERROR_TTL_MS)));
                    pw.needs_redraw = true;
                }
            }
            Ime::Disabled => {
                pw.input.ime_composing = false;
            }
        }
    }

    fn handle_key(&mut self, event_loop: &ActiveEventLoop, window_id: WindowId, event: &KeyEvent) {
        let now = now_ms();
        let (target_device, mods, pending, ime_composing) = {
            let Some(pw) = self.windows.get_mut(&window_id) else {
                return;
            };
            let raw_snap = pw
                .device_id
                .as_deref()
                .and_then(|id| self.client.snapshot_for(id, now));
            let snap = pw.effective_snapshot(raw_snap.as_ref());
            let pending = active_pending_approval_for_window(snap.as_ref(), now);
            (
                pw.device_id.clone(),
                pw.input.modifiers.state(),
                pending,
                pw.input.ime_composing,
            )
        };

        // While an IME preedit session is active (e.g. Chinese/Japanese/Korean composition), let
        // `WindowEvent::Ime(Ime::Commit)` deliver the finalized text unless a Cmd/Ctrl shortcut
        // is pressed.
        if ime_composing && !(mods.super_key() || mods.control_key()) {
            return;
        }

        let action = resolve_key_action_with_physical_and_approval(
            &event.logical_key,
            Some(event.physical_key),
            event.text.as_deref(),
            mods,
            event.state,
            pending.is_some(),
        );

        match action {
            KeyDispatchAction::None => {}
            KeyDispatchAction::CloseWindow => {
                self.close_single_window(event_loop, window_id);
            }
            KeyDispatchAction::QuitApp => {
                self.ensure_cleanup();
                event_loop.exit();
            }
            KeyDispatchAction::CycleFocus => {
                if self.window_order.len() > 1
                    && let Some(pos) = self.window_order.iter().position(|id| *id == window_id)
                {
                    let next_wid = self.window_order[(pos + 1) % self.window_order.len()];
                    if let Some(next_pw) = self.windows.get(&next_wid) {
                        next_pw.window.focus_window();
                    }
                }
            }
            KeyDispatchAction::Takeover => {
                if let Some(target) = target_device {
                    self.client.takeover(&target, "desktop_shortcut_takeover");
                    if let Some(pw) = self.windows.get_mut(&window_id) {
                        pw.needs_redraw = true;
                    }
                }
            }
            KeyDispatchAction::Release => {
                if let Some(target) = target_device {
                    self.client.release(&target);
                    if let Some(pw) = self.windows.get_mut(&window_id) {
                        pw.needs_redraw = true;
                    }
                }
            }
            KeyDispatchAction::ApprovePending => {
                if let Some((target, approval_id)) = pending {
                    self.client.approve_pending(&target, approval_id);
                    let updated_raw = self.client.snapshot_for(&target, now);
                    if let Some(pw) = self.windows.get_mut(&window_id) {
                        pw.optimistically_cleared_approval = Some(approval_id);
                        let (_, _, sf) = pw.logical_viewport();
                        let updated_owned = pw.effective_snapshot(updated_raw.as_ref());
                        let effects = pw.input.sync_tile_and_cursor(
                            updated_owned.as_ref(),
                            &pw.layout,
                            pw.cursor_phys,
                            sf,
                            now,
                        );
                        pw.needs_redraw = true;
                        pw.apply_cursor_effects(effects);
                    }
                }
            }
            KeyDispatchAction::DismissPending => {
                if let Some((target, approval_id)) = pending {
                    self.client.dismiss_pending(&target, approval_id);
                    let updated_tile = self.client.snapshot_for(&target, now);
                    if let Some(pw) = self.windows.get_mut(&window_id) {
                        let (_, _, sf) = pw.logical_viewport();
                        let effects = pw.input.sync_tile_and_cursor(
                            updated_tile.as_ref(),
                            &pw.layout,
                            pw.cursor_phys,
                            sf,
                            now,
                        );
                        pw.needs_redraw = true;
                        pw.apply_cursor_effects(effects);
                    }
                }
            }
            KeyDispatchAction::PasteClipboard => {
                if let Some(target) = target_device {
                    let client = self.client.clone();
                    self.rt.spawn(async move {
                        let result = read_host_clipboard_text_result_async().await;
                        let _ = dispatch_clipboard_paste_result(&client, &target, result);
                    });
                }
            }
            KeyDispatchAction::SendKey(key) => {
                if let Some(target) = target_device
                    && !dispatch_key_or_record_error(&self.client, &target, key)
                    && let Some(pw) = self.windows.get_mut(&window_id)
                {
                    pw.active_input_error_window =
                        Some((now, now.saturating_add(crate::client::INPUT_ERROR_TTL_MS)));
                    pw.needs_redraw = true;
                }
            }
            KeyDispatchAction::SendText(text) => {
                if let Some(target) = target_device
                    && !dispatch_text_or_record_error(
                        &self.client,
                        &target,
                        text,
                        "Device mirror stream is not ready for text input",
                    )
                    && let Some(pw) = self.windows.get_mut(&window_id)
                {
                    pw.active_input_error_window =
                        Some((now, now.saturating_add(crate::client::INPUT_ERROR_TTL_MS)));
                    pw.needs_redraw = true;
                }
            }
        }
    }

    fn ensure_cleanup(&mut self) {
        let mut pending_ups: Vec<(String, HumanInputEvent)> = Vec::new();
        for pw in self.windows.values_mut() {
            if let Some(up) = pw.input.cancel_active_scroll() {
                pending_ups.push(up);
            }
            if pw.input.dragging
                && let Some(tile) = pw.layout.tile.as_ref()
            {
                let (_, _, sf) = pw.logical_viewport();
                let (lx, ly) = physical_to_logical(pw.cursor_phys.0, pw.cursor_phys.1, sf);
                let (dx, dy) = map_logical_to_device(tile, lx, ly);
                pending_ups.push((
                    tile.device_id.clone(),
                    HumanInputEvent::PointerUp { x: dx, y: dy },
                ));
            }
            let effects = pw.input.on_shutdown(pw.cursor_phys);
            pw.apply_os_cursor_effects(effects);
        }
        for (dev_id, ev) in pending_ups {
            let _ = self.client.send_input(&dev_id, ev);
        }
        // Drop all per-window surfaces cleanly BEFORE shutting down daemon / dropping GpuContext.
        self.windows.clear();
        self.window_order.clear();
        if !self.cleaned_up {
            self.cleaned_up = true;
            let closed = self.client.shutdown_blocking(&self.rt);
            info!(closed_sessions = closed, "cleaned up mgo sessions");
        }
    }
}

impl ApplicationHandler<UserWakeEvent> for MirrorApp {
    fn resumed(&mut self, event_loop: &ActiveEventLoop) {
        if !self.windows.is_empty() {
            return;
        }
        if let Err(err) = self.spawn_independent_window(event_loop, None) {
            error!(error = %err, "failed to create initial mgo window");
            event_loop.exit();
            return;
        }
        self.reconcile_devices(event_loop);
    }

    fn user_event(&mut self, event_loop: &ActiveEventLoop, _event: UserWakeEvent) {
        self.wake_pending.store(false, Ordering::Release);
        if self.windows.is_empty() {
            return;
        }
        self.reconcile_devices(event_loop);
    }

    fn about_to_wait(&mut self, event_loop: &ActiveEventLoop) {
        let now_inst = Instant::now();
        let now = now_ms();
        let mut earliest_deadline: Option<Instant> = None;
        let mut flushed_events: Vec<(String, HumanInputEvent)> = Vec::new();
        let mut pruned_any_input_error = false;

        for pw in self.windows.values_mut() {
            // 1. Flush any coalesced 60Hz drag move whose 16ms cadence just came due.
            if let Some((mx, my)) = pw.input.flush_due_drag_move(now_inst)
                && let Some(dev_id) = pw.device_id.as_deref()
            {
                flushed_events.push((
                    dev_id.to_string(),
                    HumanInputEvent::PointerMove { x: mx, y: my },
                ));
            }

            // 1b. Advance active continuous trackpad/wheel timers (60Hz coalesced flush, smooth
            //     wheel easing, settled wheel release, and 250ms stuck-finger safety timeout).
            flushed_events.extend(pw.input.tick_scroll(now_inst));

            // 2. Expire crisp 130ms nav-button press flash cleanly without polling.
            if pw.input.prune_expired_nav_press(now_inst) {
                pw.needs_redraw = true;
            }

            // 3. Drive smooth fade-in/fade-out and expire transient 4s daemon `input_error` toast
            //    pill cleanly without polling during the steady full-opacity plateau.
            if let Some((rec_ms, exp_ms)) = pw.active_input_error_window {
                if now >= exp_ms {
                    pw.active_input_error_window = None;
                    pw.needs_redraw = true;
                    pruned_any_input_error = true;
                } else {
                    let fade_in_end = rec_ms.saturating_add(INPUT_ERROR_FADE_IN_MS);
                    let fade_out_start = exp_ms.saturating_sub(INPUT_ERROR_FADE_OUT_MS);
                    let in_fade_animation = now < fade_in_end || now >= fade_out_start;
                    let wait_ms = if in_fade_animation {
                        pw.needs_redraw = true;
                        16u64
                    } else {
                        fade_out_start.saturating_sub(now).clamp(1, 10_000)
                    };
                    let deadline = now_inst + StdDuration::from_millis(wait_ms);
                    earliest_deadline = Some(match earliest_deadline {
                        Some(prev) => prev.min(deadline),
                        None => deadline,
                    });
                }
            }

            if let Some(d) = pw.input.next_timer_deadline() {
                earliest_deadline = Some(match earliest_deadline {
                    Some(prev) => prev.min(d),
                    None => d,
                });
            }

            // Coalesce all pending redraw requests per window to strictly ONE per event-loop turn!
            if pw.needs_redraw || pw.input.hover_chrome.is_animating() {
                pw.request_redraw_if_visible();
            }
        }

        if pruned_any_input_error {
            let _ = self.client.prune_expired_input_errors(now);
        }
        for (dev_id, ev) in flushed_events {
            let _ = self.client.send_input(&dev_id, ev);
        }

        // Suspend strictly on ControlFlow::Wait when idle (0 redraws, <1% CPU), or wake exactly
        // at the earliest transient timer deadline via ControlFlow::WaitUntil (zero polling!).
        if let Some(deadline) = earliest_deadline {
            event_loop.set_control_flow(ControlFlow::WaitUntil(deadline));
        } else {
            event_loop.set_control_flow(ControlFlow::Wait);
        }
    }

    fn window_event(
        &mut self,
        event_loop: &ActiveEventLoop,
        window_id: WindowId,
        event: WindowEvent,
    ) {
        if !self.windows.contains_key(&window_id) {
            return;
        }

        match event {
            WindowEvent::CloseRequested => {
                self.close_single_window(event_loop, window_id);
            }
            WindowEvent::Moved(pos) => {
                if let Some(pw) = self.windows.get_mut(&window_id) {
                    let sf = sanitize_scale_factor(pw.scale_factor);
                    pw.last_logical_rect.x = (pos.x as f64 / sf) as f32;
                    pw.last_logical_rect.y = (pos.y as f64 / sf) as f32;
                }
            }
            WindowEvent::Resized(new_size) => {
                if !should_skip_redraw(new_size.width, new_size.height) {
                    let now = now_ms();
                    let snapshots = self.client.snapshots();
                    if let Some(pw) = self.windows.get_mut(&window_id) {
                        if let Some(gpu) = self.gpu.as_ref() {
                            pw.surface_renderer
                                .resize(gpu, new_size.width, new_size.height);
                        }
                        let sf = sanitize_scale_factor(pw.scale_factor);
                        let vw = (new_size.width as f64 / sf) as f32;
                        let vh = (new_size.height as f64 / sf) as f32;
                        let raw_snap = pw
                            .device_id
                            .as_deref()
                            .and_then(|id| snapshots.iter().find(|s| s.descriptor.id == id));
                        let snap_owned = pw.effective_snapshot(raw_snap);
                        let snap = snap_owned.as_ref();
                        let spec = snap.map(Self::build_spec).or_else(|| pw.fallback_spec());
                        pw.layout = compute_window_layout(vw, vh, spec.as_ref());
                        pw.last_logical_rect.w = vw;
                        pw.last_logical_rect.h = vh;
                        pw.update_ime_cursor_area();
                        if pw.input.cursor_inside_window {
                            let _ = pw.input.sync_hover_chrome(
                                &pw.layout.chrome,
                                pw.cursor_phys,
                                sf,
                                Instant::now(),
                            );
                        }
                        let _ = pw.input.on_geometry_changed();
                        let effects = pw.input.sync_tile_and_cursor(
                            snap,
                            &pw.layout,
                            pw.cursor_phys,
                            sf,
                            now,
                        );
                        pw.apply_os_cursor_effects(effects);
                        pw.needs_redraw = true;
                    }
                }
            }
            WindowEvent::ScaleFactorChanged { scale_factor, .. } => {
                let now = now_ms();
                let device_id_opt = self
                    .windows
                    .get(&window_id)
                    .and_then(|pw| pw.device_id.clone());
                let raw_snap = device_id_opt
                    .as_deref()
                    .and_then(|id| self.client.snapshot_for(id, now));
                if let Some(pw) = self.windows.get_mut(&window_id) {
                    let old_sf = pw.scale_factor;
                    let new_sf = sanitize_scale_factor(scale_factor);
                    pw.scale_factor = new_sf;
                    pw.cursor_phys = rescale_cursor_physical(pw.cursor_phys, old_sf, new_sf);

                    let snap_owned = pw.effective_snapshot(raw_snap.as_ref());
                    let snap = snap_owned.as_ref();
                    let spec = snap.map(Self::build_spec).or_else(|| pw.fallback_spec());

                    // Keep THIS phone window bounded inside the new monitor's work area.
                    let (vw, vh, _) = pw.logical_viewport();
                    let (mon_w, mon_h) = pw.monitor_logical_size();
                    let (max_w, max_h) = monitor_work_area_bounds(mon_w, mon_h);
                    if (vw > max_w + 1.0 || vh > max_h + 1.0)
                        && let Some(gpu) = self.gpu.as_ref()
                    {
                        pw.resize_to_ideal(gpu, spec.as_ref());
                    }

                    let (vw, vh, sf) = pw.logical_viewport();
                    pw.layout = compute_window_layout(vw, vh, spec.as_ref());
                    pw.update_ime_cursor_area();
                    if pw.input.cursor_inside_window {
                        let _ = pw.input.sync_hover_chrome(
                            &pw.layout.chrome,
                            pw.cursor_phys,
                            sf,
                            Instant::now(),
                        );
                    }
                    let _ = pw.input.on_geometry_changed();
                    let effects =
                        pw.input
                            .sync_tile_and_cursor(snap, &pw.layout, pw.cursor_phys, sf, now);
                    pw.apply_os_cursor_effects(effects);
                    pw.needs_redraw = true;
                }
            }
            WindowEvent::ModifiersChanged(mods) => {
                if let Some(pw) = self.windows.get_mut(&window_id) {
                    pw.input.modifiers = mods;
                }
            }
            WindowEvent::Focused(true) => {
                if let Some(pw) = self.windows.get_mut(&window_id) {
                    pw.update_ime_cursor_area();
                    let (_, _, sf) = pw.logical_viewport();
                    let effects = pw.input.on_focus_gained(&pw.layout, pw.cursor_phys, sf);
                    pw.apply_cursor_effects(effects);
                }
            }
            WindowEvent::Focused(false) => {
                let pointer_up = if let Some(pw) = self.windows.get_mut(&window_id) {
                    let (_, _, sf) = pw.logical_viewport();
                    let (pointer_up, needs_chrome_redraw, effects) = pw.input.on_focus_lost(
                        pw.layout.tile.as_ref(),
                        pw.cursor_phys,
                        sf,
                        Instant::now(),
                    );
                    pw.apply_cursor_effects(effects);
                    if needs_chrome_redraw {
                        pw.needs_redraw = true;
                    }
                    pointer_up
                } else {
                    None
                };
                if let Some((dev_id, ev)) = pointer_up {
                    let _ = self.client.send_input(&dev_id, ev);
                }
            }
            WindowEvent::CursorMoved { position, .. } => {
                self.handle_pointer_move(window_id, position.x, position.y);
            }
            WindowEvent::CursorLeft { .. } => {
                let scroll_up = if let Some(pw) = self.windows.get_mut(&window_id) {
                    let up = pw.input.cancel_active_scroll();
                    let (needs_chrome_redraw, effects) =
                        pw.input.on_cursor_left(pw.cursor_phys, Instant::now());
                    pw.apply_cursor_effects(effects);
                    if needs_chrome_redraw {
                        pw.needs_redraw = true;
                    }
                    up
                } else {
                    None
                };
                if let Some((dev_id, ev)) = scroll_up {
                    let _ = self.client.send_input(&dev_id, ev);
                }
            }
            WindowEvent::MouseInput {
                state,
                button: MouseButton::Left,
                ..
            } => {
                self.handle_pointer_button(event_loop, window_id, state);
            }
            WindowEvent::MouseWheel { delta, phase, .. } => {
                self.handle_mouse_wheel(window_id, delta, phase);
            }
            WindowEvent::KeyboardInput { event, .. } => {
                self.handle_key(event_loop, window_id, &event);
            }
            WindowEvent::Ime(ime) => {
                self.handle_ime(window_id, ime);
            }
            WindowEvent::RedrawRequested => {
                let now = now_ms();
                let now_inst = Instant::now();
                let device_id_opt = self
                    .windows
                    .get(&window_id)
                    .and_then(|pw| pw.device_id.clone());
                let raw_snap = device_id_opt
                    .as_deref()
                    .and_then(|id| self.client.snapshot_for(id, now));
                let connected = self.client.daemon_connected();

                let Some(gpu) = self.gpu.as_ref() else {
                    return;
                };
                let Some(pw) = self.windows.get_mut(&window_id) else {
                    return;
                };
                pw.redraw_in_flight = false;

                let sz = pw.window.inner_size();
                if should_skip_redraw(sz.width, sz.height) {
                    return;
                }

                let snap_owned = pw.effective_snapshot(raw_snap.as_ref());
                let snap = snap_owned.as_ref();
                pw.active_input_error_window = snap
                    .and_then(|s| s.last_input_error.as_ref())
                    .filter(|e| is_input_error_active(e, now))
                    .map(|e| (e.received_at_ms, e.expires_at_ms));

                // Ensure layout & cursor state reflect latest snapshot for THIS window.
                let (_, _, sf) = pw.logical_viewport();
                let effects =
                    pw.input
                        .sync_tile_and_cursor(snap, &pw.layout, pw.cursor_phys, sf, now);
                pw.apply_os_cursor_effects(effects);

                // Advance smooth outer hover chrome animation ONLY on THIS window (160ms ease-out
                // cubic reveal, 180ms ease-in-out hide) and stop requesting redraws once settled!
                let (chrome_alpha, chrome_animating) = pw.input.hover_chrome.advance(now_inst);
                let _ = pw.input.prune_expired_nav_press(now_inst);

                let (vw, vh, sf) = pw.logical_viewport();
                let sdf_cursor = pw.input.active_sdf_cursor(pw.cursor_phys, sf);
                let chrome_render = OuterChromeRenderState {
                    layout: &pw.layout.chrome,
                    alpha: chrome_alpha,
                    scale_factor: sf as f32,
                    hovering_traffic_lights: pw.input.hovering_traffic_lights,
                    pinned: pw.input.pinned,
                    hovered_nav_button: pw.input.hovered_nav_button,
                    pressed_nav_button: pw.input.active_pressed_nav_button(now_inst),
                };

                match pw.surface_renderer.render(
                    gpu,
                    vw,
                    vh,
                    snap,
                    &pw.layout,
                    chrome_render,
                    connected,
                    sdf_cursor,
                ) {
                    Ok(()) => {
                        pw.last_rendered_sig = Some(WindowRenderSignature::from_state(
                            pw.device_id.as_deref(),
                            snap,
                            connected,
                            now,
                        ));
                        pw.needs_redraw = chrome_animating;
                    }
                    Err(wgpu::SurfaceError::Lost | wgpu::SurfaceError::Outdated) => {
                        let sz = pw.window.inner_size();
                        if !should_skip_redraw(sz.width, sz.height) {
                            pw.surface_renderer.resize(gpu, sz.width, sz.height);
                            pw.needs_redraw = true;
                        }
                    }
                    Err(err) => {
                        warn!(?window_id, error = ?err, "wgpu per-window render error");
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
    use super::{
        APP_DISPLAY_NAME, ApprovalClickOutcome, CloseWindowOutcome, ContinuousScrollState,
        CursorSyncEffects, HEADER_INTERACTIVE_MIN_ALPHA, HOVER_CHROME_HIDE_SECS,
        HOVER_CHROME_REVEAL_SECS, HoverChromeAnimation, InteractionState, KeyDispatchAction,
        MultiWindowCoordinator, NAV_BUTTON_PRESS_FLASH_MS, POINTER_MOVE_COALESCE_INTERVAL,
        PointerPressOutcome, SCROLL_IDLE_SAFETY_TIMEOUT, WHEEL_DEBOUNCE_DURATION,
        WHEEL_NOTCH_SCREEN_FRACTION, WHEEL_SETTLE_PAUSE, active_pending_approval_for_window,
        compute_ime_cursor_area, compute_scroll_origin, dispatch_clipboard_paste_result,
        dispatch_key_or_record_error, dispatch_text_or_record_error, ease_in_out_cubic,
        ease_out_cubic, rescale_cursor_physical, resolve_key_action,
        resolve_key_action_with_approval, resolve_key_action_with_physical,
        resolve_key_action_with_physical_and_approval, resolve_window_title,
        route_approval_pill_click, route_pointer_press, sanitize_ime_commit_text,
        should_skip_redraw, trackpad_delta_to_device, wheel_line_delta_to_device,
    };
    use crate::client::{DaemonClientHandle, TileSnapshot, WsClientMessage};
    use crate::clipboard::ClipboardReadError;
    use crate::cursor::{CursorState, TouchCursorStyle, resolve_cursor_state_with_approvals};
    use crate::layout::{
        TileSpec, TopNavButton, compute_ideal_window_size, compute_window_layout, hit_test_physical,
    };
    use mgo_core::{
        ConnectionState, ControlOwner, DeviceCapabilities, DeviceDescriptor, HumanInputEvent,
        LatencyStats, PendingApproval, Platform, TargetKind,
    };
    use std::sync::Arc;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::time::{Duration, Instant};
    use uuid::Uuid;
    use winit::dpi::PhysicalPosition;
    use winit::event::{ElementState, MouseScrollDelta, TouchPhase};
    use winit::keyboard::{Key, ModifiersState, NamedKey};
    use winit::window::CursorIcon;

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
                display_corner_radii_px: None,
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

    fn single_phone_layout(id: &str, w: u32, h: u32) -> (f32, f32, crate::layout::WindowLayout) {
        let platform = if id.starts_with("ios:") {
            Some(Platform::Ios)
        } else if id.starts_with("android:") {
            Some(Platform::Android)
        } else if id.starts_with("harmony:") {
            Some(Platform::HarmonyOs)
        } else {
            Some(Platform::Android)
        };
        let spec = TileSpec {
            device_id: id.to_string(),
            device_width: w,
            device_height: h,
            platform,
            is_desktop: false,
            display_corner_radii_px: None,
        };
        let (vw, vh) = compute_ideal_window_size(Some(&spec), 1440.0, 900.0);
        let wl = compute_window_layout(vw, vh, Some(&spec));
        (vw, vh, wl)
    }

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
    fn independent_per_window_hover_chrome_isolation() {
        let t0 = Instant::now();
        let (_, _, wl_a) = single_phone_layout("ios:phone-a", 1170, 2532);
        let (_, _, wl_b) = single_phone_layout("android:phone-b", 1080, 2400);

        let mut coord: MultiWindowCoordinator<u64> = MultiWindowCoordinator::default();
        coord.open_placeholder(1);
        let mut next_id = 2u64;
        coord.reconcile(&["ios:phone-a", "android:phone-b"], || {
            let id = next_id;
            next_id += 1;
            id
        });
        assert_eq!(coord.windows.len(), 2);

        // Hover ONLY Window A's top outer header strip -> reveals Window A chrome while Window B
        // stays 100% hidden (`alpha == 0.0`, `target_revealed == false`, zero redraws)!
        let hdr_a = (
            (wl_a.chrome.header_rect.x + wl_a.chrome.header_rect.w * 0.5) as f64 * 2.0,
            (wl_a.chrome.header_rect.y + wl_a.chrome.header_rect.h * 0.5) as f64 * 2.0,
        );
        {
            let win_a = coord.windows.get_mut(&1).expect("window A");
            win_a.input.cursor_inside_window = true;
            assert!(win_a.input.sync_hover_chrome(&wl_a.chrome, hdr_a, 2.0, t0));
            let (alpha_a, anim_a) = win_a
                .input
                .hover_chrome
                .advance(t0 + Duration::from_millis(200));
            assert_eq!(alpha_a, 1.0);
            assert!(!anim_a);
        }

        // Verify Window B is completely untouched!
        {
            let win_b = coord.windows.get_mut(&2).expect("window B");
            assert!(!win_b.input.hover_chrome.target_revealed());
            assert_eq!(win_b.input.hover_chrome.alpha(), 0.0);
            assert!(!win_b.input.hover_chrome.is_animating());
            assert_eq!(
                win_b
                    .input
                    .hover_chrome
                    .advance(t0 + Duration::from_millis(200)),
                (0.0, false)
            );
            assert!(!win_b.input.hovering_traffic_lights);
            // Moving pointer inside Window B's phone screen keeps Window B chrome strictly 0.0!
            let tile_b = wl_b.tile.as_ref().expect("tile B");
            let screen_b = (
                (tile_b.screen_rect.x + tile_b.screen_rect.w * 0.5) as f64 * 2.0,
                (tile_b.screen_rect.y + tile_b.screen_rect.h * 0.5) as f64 * 2.0,
            );
            win_b.input.cursor_inside_window = true;
            assert!(!win_b.input.sync_hover_chrome(
                &wl_b.chrome,
                screen_b,
                2.0,
                t0 + Duration::from_millis(210)
            ));
            assert_eq!(win_b.input.hover_chrome.alpha(), 0.0);
        }

        // Moving Window A pointer down into Phone A's screen smoothly hides ONLY Window A!
        let tile_a = wl_a.tile.as_ref().expect("tile A");
        let screen_a = (
            (tile_a.screen_rect.x + tile_a.screen_rect.w * 0.5) as f64 * 2.0,
            (tile_a.screen_rect.y + tile_a.screen_rect.h * 0.5) as f64 * 2.0,
        );
        let win_a = coord.windows.get_mut(&1).expect("window A");
        assert!(win_a.input.sync_hover_chrome(
            &wl_a.chrome,
            screen_a,
            2.0,
            t0 + Duration::from_millis(220)
        ));
        let (alpha_done, anim_done) = win_a
            .input
            .hover_chrome
            .advance(t0 + Duration::from_millis(450));
        assert_eq!(alpha_done, 0.0);
        assert!(!anim_done);
    }

    #[test]
    fn independent_window_close_suppresses_reopen_until_unplug_replug_and_last_close_exits() {
        let mut coord: MultiWindowCoordinator<u64> = MultiWindowCoordinator::default();
        let mut next_id = 2u64;
        let mut alloc = || {
            let id = next_id;
            next_id += 1;
            id
        };

        // 1. Startup with 0 devices -> 1 minimal waiting placeholder window (wid=1).
        coord.open_placeholder(1);
        let p0 = coord.reconcile(&[], &mut alloc);
        assert!(p0.close_windows.is_empty());
        assert!(p0.spawn_devices.is_empty());
        assert_eq!(coord.windows.len(), 1);
        assert_eq!(coord.windows[&1].device_id, None);

        // 2. Phone A connects -> seamlessly binds placeholder wid=1 (NO extra flashing window!).
        let p1 = coord.reconcile(&["phone-a"], &mut alloc);
        assert_eq!(p1.bind_placeholder, Some((1, "phone-a".to_string())));
        assert!(p1.spawn_devices.is_empty());
        assert_eq!(coord.windows.len(), 1);
        assert_eq!(coord.windows[&1].device_id.as_deref(), Some("phone-a"));

        // 3. Phone B connects -> spawns fresh independent window wid=2!
        let p2 = coord.reconcile(&["phone-a", "phone-b"], &mut alloc);
        assert_eq!(p2.spawn_devices, vec!["phone-b".to_string()]);
        assert_eq!(coord.windows.len(), 2);
        assert_eq!(coord.windows[&2].device_id.as_deref(), Some("phone-b"));

        // 4. User clicks Red Close on Phone A (wid=1):
        //    - Closes ONLY wid=1; Phone B (wid=2) stays 100% alive & uninterrupted!
        //    - Records "phone-a" in user_dismissed_devices.
        //    - Does NOT exit app!
        let close_a = coord.close_window(1);
        assert_eq!(
            close_a,
            CloseWindowOutcome {
                dismissed_device_id: Some("phone-a".to_string()),
                should_exit_app: false,
            }
        );
        assert_eq!(coord.windows.len(), 1);
        assert!(coord.windows.contains_key(&2));
        assert!(coord.user_dismissed_devices.contains("phone-a"));

        // 5. Subsequent hotplug polls while Phone A is STILL plugged in MUST NOT reopen Phone A!
        let p_still_plugged = coord.reconcile(&["phone-a", "phone-b"], &mut alloc);
        assert!(p_still_plugged.spawn_devices.is_empty());
        assert_eq!(coord.windows.len(), 1);
        assert!(coord.user_dismissed_devices.contains("phone-a"));

        // 6. User physically UNPLUGS Phone A -> clears "phone-a" from user_dismissed_devices!
        let p_unplug_a = coord.reconcile(&["phone-b"], &mut alloc);
        assert!(p_unplug_a.spawn_devices.is_empty());
        assert!(p_unplug_a.close_windows.is_empty());
        assert!(!coord.user_dismissed_devices.contains("phone-a"));
        assert_eq!(coord.windows.len(), 1);

        // 7. User REPLUGS Phone A -> spawns a fresh independent window wid=3!
        let p_replug_a = coord.reconcile(&["phone-a", "phone-b"], &mut alloc);
        assert_eq!(p_replug_a.spawn_devices, vec!["phone-a".to_string()]);
        assert_eq!(coord.windows.len(), 2);
        assert_eq!(coord.windows[&3].device_id.as_deref(), Some("phone-a"));

        // 8. User closes Phone B (wid=2), then closes Phone A (wid=3, the LAST open window) ->
        //    closing the LAST open window sets `should_exit_app = true`!
        let close_b = coord.close_window(2);
        assert!(!close_b.should_exit_app);
        assert_eq!(coord.windows.len(), 1);

        let close_last = coord.close_window(3);
        assert_eq!(
            close_last,
            CloseWindowOutcome {
                dismissed_device_id: Some("phone-a".to_string()),
                should_exit_app: true,
            }
        );
        assert!(coord.windows.is_empty());
    }

    #[test]
    fn physical_unplug_closes_only_unplugged_window_and_all_unplugged_returns_to_placeholder() {
        let mut coord: MultiWindowCoordinator<u64> = MultiWindowCoordinator::default();
        let mut next_id = 2u64;
        let mut alloc = || {
            let id = next_id;
            next_id += 1;
            id
        };

        coord.open_placeholder(1);
        coord.reconcile(&["phone-a", "phone-b"], &mut alloc);
        assert_eq!(coord.windows.len(), 2);

        // Unplug Phone A while Phone B remains connected -> closes ONLY Phone A (wid=1).
        let p_unplug_a = coord.reconcile(&["phone-b"], &mut alloc);
        assert_eq!(p_unplug_a.close_windows, vec![1]);
        assert_eq!(p_unplug_a.reset_to_placeholder, None);
        assert_eq!(coord.windows.len(), 1);
        assert_eq!(coord.windows[&2].device_id.as_deref(), Some("phone-b"));

        // Unplug remaining Phone B -> transitions wid=2 smoothly back to 1 waiting placeholder
        // window (does NOT crash or leave 0 windows!).
        let p_unplug_all = coord.reconcile(&[], &mut alloc);
        assert_eq!(p_unplug_all.reset_to_placeholder, Some(2));
        assert!(p_unplug_all.close_windows.is_empty());
        assert_eq!(coord.windows.len(), 1);
        assert_eq!(coord.windows[&2].device_id, None);

        // Reconnect a fresh Phone C -> seamlessly rebinds placeholder wid=2!
        let p_rebind = coord.reconcile(&["phone-c"], &mut alloc);
        assert_eq!(p_rebind.bind_placeholder, Some((2, "phone-c".to_string())));
        assert_eq!(coord.windows.len(), 1);
        assert_eq!(coord.windows[&2].device_id.as_deref(), Some("phone-c"));
    }

    #[test]
    fn hover_chrome_animation_eases_reveal_and_hide_reverses_smoothly_and_stops_idle_redraws() {
        let t0 = Instant::now();
        let mut anim = HoverChromeAnimation::new(t0);

        assert_eq!(anim.alpha(), 0.0);
        assert!(!anim.is_animating());
        assert_eq!(anim.advance(t0 + Duration::from_secs(5)), (0.0, false));
        assert!(!anim.set_target(false, t0 + Duration::from_secs(5)));

        let r0 = t0 + Duration::from_secs(6);
        assert!(anim.set_target(true, r0));
        assert!(anim.is_animating());

        let (a_quarter, busy_q) = anim.advance(r0 + Duration::from_millis(40));
        assert!(busy_q);
        assert!((a_quarter - ease_out_cubic(0.25)).abs() < 1e-3);

        let (a_half, busy_h) = anim.advance(r0 + Duration::from_millis(80));
        assert!(busy_h);
        assert!(a_half > a_quarter && (a_half - ease_out_cubic(0.50)).abs() < 1e-3);

        let (a_done, busy_done) =
            anim.advance(r0 + Duration::from_secs_f32(HOVER_CHROME_REVEAL_SECS));
        assert_eq!(a_done, 1.0);
        assert!(!busy_done);
        assert!(!anim.is_animating());
        assert_eq!(anim.advance(r0 + Duration::from_secs(2)), (1.0, false));

        let h0 = r0 + Duration::from_secs(3);
        assert!(anim.set_target(false, h0));
        assert!(anim.is_animating());

        let (h_quarter, busy_hq) = anim.advance(h0 + Duration::from_millis(45));
        assert!(busy_hq);
        assert!((h_quarter - (1.0 - ease_in_out_cubic(0.25))).abs() < 1e-3);

        let (h_done, busy_hdone) =
            anim.advance(h0 + Duration::from_secs_f32(HOVER_CHROME_HIDE_SECS));
        assert_eq!(h_done, 0.0);
        assert!(!busy_hdone);
        assert!(!anim.is_animating());

        // Mid-flight reversal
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
        let (_, _, wl) = single_phone_layout("ios:phone-1", 1170, 2532);
        let tile = wl.tile.as_ref().expect("phone tile");
        let tile_snap = make_tile_snapshot("ios:phone-1", None);
        let chrome = &wl.chrome;

        // 1. Clicking the VERY TOP PIXEL of the phone screen ALWAYS dispatches PhoneTouch —
        //    BOTH when chrome is idle (0.0) AND revealed (1.0), across 1x/2x/3x DPI!
        for &alpha in &[0.0_f32, 1.0_f32] {
            for &scale in &[1.0_f64, 2.0_f64, 3.0_f64] {
                let top_cx = tile.screen_rect.x + tile.screen_rect.w * 0.5;
                let top_y = tile.screen_rect.y;
                let outcome = route_pointer_press(
                    Some(&tile_snap),
                    &wl,
                    alpha,
                    (top_cx as f64 * scale, top_y as f64 * scale),
                    scale,
                    now,
                );
                assert!(
                    matches!(
                        outcome,
                        PointerPressOutcome::PhoneTouch { ref device_id, device_y: 0, .. }
                            if device_id == "ios:phone-1"
                    ),
                    "alpha={alpha} scale={scale}: top pixel produced {outcome:?}"
                );
            }
        }

        // 2. External macOS traffic lights in top outer header:
        assert_eq!(
            route_pointer_press(
                Some(&tile_snap),
                &wl,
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
                Some(&tile_snap),
                &wl,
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
                Some(&tile_snap),
                &wl,
                1.0,
                (
                    chrome.pin_button.cx as f64 * 2.0,
                    chrome.pin_button.cy as f64 * 2.0
                ),
                2.0,
                now
            ),
            PointerPressOutcome::TogglePin
        );
        let drag_x = (chrome.traffic_light_cluster_rect.right() + chrome.back_button.x) * 0.5;
        let drag_y = chrome.header_rect.y + chrome.header_rect.h * 0.5;
        assert_eq!(
            route_pointer_press(
                Some(&tile_snap),
                &wl,
                1.0,
                (drag_x as f64 * 2.0, drag_y as f64 * 2.0),
                2.0,
                now
            ),
            PointerPressOutcome::DragWindow
        );

        // Top-right nav buttons route right-to-left: AppSwitch -> Home -> Back (NEVER DragWindow!).
        for (rect, expected_btn) in [
            (chrome.app_switch_button, TopNavButton::AppSwitch),
            (chrome.home_button, TopNavButton::Home),
            (chrome.back_button, TopNavButton::Back),
        ] {
            let cx = (rect.x + rect.w * 0.5) as f64 * 2.0;
            let cy = (rect.y + rect.h * 0.5) as f64 * 2.0;
            assert_eq!(
                route_pointer_press(Some(&tile_snap), &wl, 1.0, (cx, cy), 2.0, now),
                PointerPressOutcome::NavButton {
                    device_id: "ios:phone-1".to_string(),
                    button: expected_btn,
                }
            );
        }

        // 3. Hovering top outer header restores OS arrow cursor and hides GPU SDF touch circle!
        let mut st = InteractionState {
            window_focused: true,
            cursor_inside_window: true,
            ..Default::default()
        };
        let screen_pt = (
            (tile.screen_rect.x + tile.screen_rect.w * 0.5) as f64 * 2.0,
            (tile.screen_rect.y + 40.0) as f64 * 2.0,
        );
        let eff_in = st.sync_tile_and_cursor(Some(&tile_snap), &wl, screen_pt, 2.0, now);
        assert!(!st.os_cursor_visible);
        assert_eq!(eff_in.set_os_cursor_visible, Some(false));
        assert!(st.active_sdf_cursor(screen_pt, 2.0).is_some());

        let header_pt = (drag_x as f64 * 2.0, drag_y as f64 * 2.0);
        let eff_hdr = st.sync_tile_and_cursor(Some(&tile_snap), &wl, header_pt, 2.0, now);
        assert!(st.os_cursor_visible);
        assert_eq!(st.os_cursor_icon, CursorIcon::Default);
        assert_eq!(eff_hdr.set_os_cursor_visible, Some(true));
        assert!(st.active_sdf_cursor(header_pt, 2.0).is_none());
    }

    #[test]
    fn continuous_trackpad_swipe_emits_single_1to1_touch_gesture() {
        let (_, _, wl) = single_phone_layout("android:oppo", 1080, 2400);
        let tile = wl.tile.as_ref().expect("tile");
        let cx = tile.screen_rect.x + tile.screen_rect.w * 0.5;
        let cy = tile.screen_rect.y + tile.screen_rect.h * 0.5;
        let sf = 2.0;
        let t0 = Instant::now();
        let mut sc = ContinuousScrollState::default();

        // macOS MayBegin + Began with zero movement arms without emitting any tap/touch.
        assert!(
            sc.on_wheel_event(
                tile,
                cx,
                cy,
                MouseScrollDelta::PixelDelta(PhysicalPosition::new(0.0, 0.0)),
                sf,
                TouchPhase::Started,
                false,
                t0,
            )
            .is_empty()
        );
        assert!(!sc.is_pointer_down());

        // Continuous two-finger horizontal glide of -120pt across 6 frames (~96ms).
        let mut all_events: Vec<HumanInputEvent> = Vec::new();
        for i in 1..=6 {
            let now = t0 + Duration::from_millis(i * 16);
            let evs = sc.on_wheel_event(
                tile,
                cx,
                cy,
                MouseScrollDelta::PixelDelta(PhysicalPosition::new(-20.0 * sf, 0.0)),
                sf,
                TouchPhase::Moved,
                false,
                now,
            );
            all_events.extend(evs.into_iter().map(|(_, ev)| ev));
        }
        assert!(sc.is_pointer_down());

        // Finger lift emits EXACTLY ONE PointerUp.
        let end_evs = sc.on_wheel_event(
            tile,
            cx,
            cy,
            MouseScrollDelta::PixelDelta(PhysicalPosition::new(0.0, 0.0)),
            sf,
            TouchPhase::Ended,
            false,
            t0 + Duration::from_millis(112),
        );
        all_events.extend(end_evs.into_iter().map(|(_, ev)| ev));
        assert!(!sc.is_pointer_down());

        let down_count = all_events
            .iter()
            .filter(|e| matches!(e, HumanInputEvent::PointerDown { .. }))
            .count();
        let move_count = all_events
            .iter()
            .filter(|e| matches!(e, HumanInputEvent::PointerMove { .. }))
            .count();
        let up_count = all_events
            .iter()
            .filter(|e| matches!(e, HumanInputEvent::PointerUp { .. }))
            .count();
        assert_eq!(down_count, 1, "must emit EXACTLY ONE PointerDown");
        assert!(move_count >= 5, "must emit continuous 60Hz PointerMoves");
        assert_eq!(up_count, 1, "must emit EXACTLY ONE PointerUp");

        // Verify exact 1:1 displacement proportional to window screen_rect width!
        let (x0, y0) = match all_events.first().unwrap() {
            HumanInputEvent::PointerDown { x, y } => (*x, *y),
            other => panic!("expected PointerDown first, got {other:?}"),
        };
        let (x_end, y_end) = match all_events.last().unwrap() {
            HumanInputEvent::PointerUp { x, y } => (*x, *y),
            other => panic!("expected PointerUp last, got {other:?}"),
        };
        let (expected_dx, _) = trackpad_delta_to_device(tile, -120.0, 0.0);
        assert_eq!(y0, y_end);
        assert!(
            ((x_end - x0) as f64 - expected_dx).abs() <= 2.0,
            "1:1 displacement mismatch: actual={}, expected={expected_dx}",
            x_end - x0
        );
    }

    #[test]
    fn post_ended_macos_momentum_and_stray_moved_emit_zero_events() {
        let (_, _, wl) = single_phone_layout("android:oppo", 1080, 2400);
        let tile = wl.tile.as_ref().expect("tile");
        let cx = tile.screen_rect.x + tile.screen_rect.w * 0.5;
        let cy = tile.screen_rect.y + tile.screen_rect.h * 0.5;
        let sf = 2.0;
        let t0 = Instant::now();
        let mut sc = ContinuousScrollState::default();

        // 1. Real two-finger swipe: Started -> Moved -> Ended.
        let _ = sc.on_wheel_event(
            tile,
            cx,
            cy,
            MouseScrollDelta::PixelDelta(PhysicalPosition::new(-16.0 * sf, 0.0)),
            sf,
            TouchPhase::Started,
            false,
            t0,
        );
        let _ = sc.on_wheel_event(
            tile,
            cx,
            cy,
            MouseScrollDelta::PixelDelta(PhysicalPosition::new(-24.0 * sf, 0.0)),
            sf,
            TouchPhase::Moved,
            false,
            t0 + Duration::from_millis(20),
        );
        let end_evs = sc.on_wheel_event(
            tile,
            cx,
            cy,
            MouseScrollDelta::PixelDelta(PhysicalPosition::new(0.0, 0.0)),
            sf,
            TouchPhase::Ended,
            false,
            t0 + Duration::from_millis(40),
        );
        assert!(matches!(
            end_evs.last().map(|(_, e)| e),
            Some(HumanInputEvent::PointerUp { .. })
        ));

        // 2. macOS winit 0.30 maps momentumPhase::Began -> TouchPhase::Started, Changed -> Moved,
        //    Ended -> Ended. With is_macos_momentum = true, ALL momentum events emit ZERO events!
        assert!(
            sc.on_wheel_event(
                tile,
                cx,
                cy,
                MouseScrollDelta::PixelDelta(PhysicalPosition::new(-40.0 * sf, 0.0)),
                sf,
                TouchPhase::Started,
                true,
                t0 + Duration::from_millis(50),
            )
            .is_empty()
        );
        for i in 1..=20 {
            assert!(
                sc.on_wheel_event(
                    tile,
                    cx,
                    cy,
                    MouseScrollDelta::PixelDelta(PhysicalPosition::new(-25.0 * sf, 0.0)),
                    sf,
                    TouchPhase::Moved,
                    true,
                    t0 + Duration::from_millis(50 + i * 16),
                )
                .is_empty(),
                "macOS momentum tick {i} must emit ZERO touch events"
            );
        }
        assert!(
            sc.on_wheel_event(
                tile,
                cx,
                cy,
                MouseScrollDelta::PixelDelta(PhysicalPosition::new(0.0, 0.0)),
                sf,
                TouchPhase::Ended,
                true,
                t0 + Duration::from_millis(400),
            )
            .is_empty()
        );

        // 3. Cross-platform defense: post-Ended Moved without a new Started also emits ZERO events.
        assert!(
            sc.on_wheel_event(
                tile,
                cx,
                cy,
                MouseScrollDelta::PixelDelta(PhysicalPosition::new(-30.0 * sf, 0.0)),
                sf,
                TouchPhase::Moved,
                false,
                t0 + Duration::from_millis(420),
            )
            .is_empty()
        );

        // 4. Deliberate new real finger gesture (Started, is_macos_momentum = false) starts
        //    immediately with zero artificial cooldown stutter!
        let fresh = sc.on_wheel_event(
            tile,
            cx,
            cy,
            MouseScrollDelta::PixelDelta(PhysicalPosition::new(15.0 * sf, 0.0)),
            sf,
            TouchPhase::Started,
            false,
            t0 + Duration::from_millis(440),
        );
        assert!(
            matches!(
                fresh.first(),
                Some((_, HumanInputEvent::PointerDown { .. }))
            ),
            "fresh deliberate user gesture must start immediately"
        );
    }

    #[test]
    fn gentle_slow_trackpad_drag_tracks_1to1_without_amplification() {
        let (_, _, wl) = single_phone_layout("android:oppo", 1080, 2400);
        let tile = wl.tile.as_ref().expect("tile");
        let cx = tile.screen_rect.x + tile.screen_rect.w * 0.5;
        let cy = tile.screen_rect.y + tile.screen_rect.h * 0.5;
        let sf = 2.0;
        let t0 = Instant::now();
        let mut sc = ContinuousScrollState::default();

        // Gentle drag of 10% of the mirror window width over 200ms.
        let total_pt = -(tile.screen_rect.w as f64) * 0.10;
        let step_pt = total_pt / 10.0;
        let mut events = Vec::new();
        events.extend(sc.on_wheel_event(
            tile,
            cx,
            cy,
            MouseScrollDelta::PixelDelta(PhysicalPosition::new(0.0, 0.0)),
            sf,
            TouchPhase::Started,
            false,
            t0,
        ));
        for i in 1..=10 {
            events.extend(sc.on_wheel_event(
                tile,
                cx,
                cy,
                MouseScrollDelta::PixelDelta(PhysicalPosition::new(step_pt * sf, 0.0)),
                sf,
                TouchPhase::Moved,
                false,
                t0 + Duration::from_millis(i * 20),
            ));
        }
        events.extend(sc.on_wheel_event(
            tile,
            cx,
            cy,
            MouseScrollDelta::PixelDelta(PhysicalPosition::new(0.0, 0.0)),
            sf,
            TouchPhase::Ended,
            false,
            t0 + Duration::from_millis(220),
        ));

        let x_start = match events.first().unwrap().1 {
            HumanInputEvent::PointerDown { x, .. } => x,
            ref other => panic!("expected PointerDown, got {other:?}"),
        };
        let x_end = match events.last().unwrap().1 {
            HumanInputEvent::PointerUp { x, .. } => x,
            ref other => panic!("expected PointerUp, got {other:?}"),
        };
        let moved_px = (x_start - x_end) as f64;
        let expected_px = 1079.0 * 0.10;
        assert!(
            (moved_px - expected_px).abs() <= 2.0,
            "10% gentle drag must move ~10% of phone screen ({expected_px:.1}px), NOT amplified ({moved_px:.1}px)"
        );
    }

    #[test]
    fn trackpad_resting_fingers_cancelled_never_emits_accidental_tap() {
        let (_, _, wl) = single_phone_layout("ios:1", 1170, 2532);
        let tile = wl.tile.as_ref().expect("tile");
        let cx = tile.screen_rect.x + tile.screen_rect.w * 0.5;
        let cy = tile.screen_rect.y + tile.screen_rect.h * 0.5;
        let t0 = Instant::now();
        let mut sc = ContinuousScrollState::default();

        assert!(
            sc.on_wheel_event(
                tile,
                cx,
                cy,
                MouseScrollDelta::PixelDelta(PhysicalPosition::new(0.0, 0.0)),
                2.0,
                TouchPhase::Started,
                false,
                t0,
            )
            .is_empty()
        );
        assert!(
            sc.on_wheel_event(
                tile,
                cx,
                cy,
                MouseScrollDelta::PixelDelta(PhysicalPosition::new(0.0, 0.0)),
                2.0,
                TouchPhase::Cancelled,
                false,
                t0 + Duration::from_millis(15),
            )
            .is_empty()
        );
        assert!(!sc.is_pointer_down());
    }

    #[test]
    fn scroll_origin_keeps_edge_gesture_margin_and_travel_room() {
        let (_, _, wl) = single_phone_layout("android:oppo", 1080, 2400);
        let tile = wl.tile.as_ref().expect("tile");
        // Cursor parked near far-left bezel while swiping left: origin shifts inside safe margin
        // with >=65% horizontal travel room while keeping cursor Y.
        let left_x = tile.screen_rect.x + 2.0;
        let mid_y = tile.screen_rect.y + tile.screen_rect.h * 0.5;
        let (ox, oy) = compute_scroll_origin(tile, left_x, mid_y, -50.0, 0.0);
        assert!(
            ox >= (1079.0 * 0.64) as i32,
            "expected ample left-swipe travel room, got {ox}"
        );
        assert!(
            ox <= (1079.0 * 0.89) as i32,
            "must stay outside right edge-Back zone, got {ox}"
        );
        assert!(
            (oy - 1200).abs() <= 4,
            "must preserve cursor Y row, got {oy}"
        );
    }

    #[test]
    fn focus_loss_finalizes_active_drag_and_clears_transient_input_state() {
        let (_, _, wl) = single_phone_layout("ios:1", 1170, 2532);
        let tile = wl.tile.as_ref().expect("tile");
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
            sdf_cursor_style: Some(TouchCursorStyle::Pressed),
            hover_chrome,
            hovering_traffic_lights: true,
            hovered_nav_button: Some(TopNavButton::Home),
            dragging: true,
            last_sent_move: Some((500, 1200)),
            ..Default::default()
        };

        let (pointer_up, had_hover, effects) = st.on_focus_lost(
            Some(tile),
            (cx_phys, cy_phys),
            2.0,
            t0 + Duration::from_millis(210),
        );
        assert!(had_hover);
        let (dev_id, ev) = pointer_up.expect("active drag must emit PointerUp on focus loss");
        assert_eq!(dev_id, "ios:1");
        assert!(matches!(ev, HumanInputEvent::PointerUp { .. }));
        assert!(!st.dragging);
        assert!(st.last_sent_move.is_none());
        assert!(!st.hover_chrome.target_revealed());
        assert!(!st.hovering_traffic_lights);
        assert_eq!(st.hovered_nav_button(), None);
        assert_eq!(st.cursor_state, CursorState::Outside);
        assert!(st.os_cursor_visible);
        assert_eq!(st.os_cursor_icon, CursorIcon::Default);
        assert!(st.active_sdf_cursor((cx_phys, cy_phys), 2.0).is_none());
        assert_eq!(effects.set_os_cursor_visible, Some(true));
        assert_eq!(effects.set_os_cursor_icon, Some(CursorIcon::Default));
        assert!(effects.request_redraw);
    }

    #[test]
    fn keyboard_mapping_covers_unicode_special_keys_shortcuts_and_modifier_suppression() {
        let none = ModifiersState::empty();
        let shift = ModifiersState::SHIFT;
        let cmd = ModifiersState::SUPER;
        let ctrl = ModifiersState::CONTROL;
        let alt = ModifiersState::ALT;

        assert_eq!(
            resolve_key_action(
                &Key::Character("a".into()),
                Some("a"),
                none,
                ElementState::Released
            ),
            KeyDispatchAction::None
        );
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
        assert_eq!(
            resolve_key_action(
                &Key::Character("x".into()),
                Some("\x03\u{F700}"),
                none,
                ElementState::Pressed
            ),
            KeyDispatchAction::None
        );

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
                KeyDispatchAction::SendKey(expected_key)
            );
        }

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
                KeyDispatchAction::QuitApp
            );
            assert_eq!(
                resolve_key_action(
                    &Key::Character("a".into()),
                    Some("a"),
                    m,
                    ElementState::Pressed
                ),
                KeyDispatchAction::SendKey("SelectAll")
            );
            assert_eq!(
                resolve_key_action(
                    &Key::Character("c".into()),
                    Some("c"),
                    m,
                    ElementState::Pressed
                ),
                KeyDispatchAction::SendKey("Copy")
            );
            assert_eq!(
                resolve_key_action(
                    &Key::Character("x".into()),
                    Some("x"),
                    m,
                    ElementState::Pressed
                ),
                KeyDispatchAction::SendKey("Cut")
            );
            assert_eq!(
                resolve_key_action(
                    &Key::Character("z".into()),
                    Some("z"),
                    m,
                    ElementState::Pressed
                ),
                KeyDispatchAction::SendKey("Undo")
            );
            assert_eq!(
                resolve_key_action(&Key::Named(NamedKey::Tab), None, m, ElementState::Pressed),
                KeyDispatchAction::CycleFocus
            );
        }

        // Unmapped Cmd/Ctrl/Cmd+Alt/Ctrl+Alt combinations remain suppressed.
        for m in [cmd, ctrl, ctrl | alt, cmd | alt] {
            assert_eq!(
                resolve_key_action(
                    &Key::Character("k".into()),
                    Some("k"),
                    m,
                    ElementState::Pressed
                ),
                KeyDispatchAction::None
            );
        }
        // Cmd+Alt+A / Ctrl+Alt+A and bare Linux-style Alt+a without composed text are suppressed.
        for m in [ctrl | alt, cmd | alt] {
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
        assert_eq!(
            resolve_key_action(
                &Key::Character("a".into()),
                None,
                alt,
                ElementState::Pressed
            ),
            KeyDispatchAction::None
        );
    }

    #[test]
    fn scale_factor_transition_preserves_pixel_accurate_hit_testing_across_1x_1_5x_2x() {
        let (_, _, wl) = single_phone_layout("phone-b", 1080, 2400);
        let tile_b = wl.tile.as_ref().expect("phone-b tile");

        let lx = tile_b.screen_rect.x + tile_b.screen_rect.w * 0.35;
        let ly = tile_b.screen_rect.y + tile_b.screen_rect.h * 0.72;
        let mut cursor_phys = (lx as f64, ly as f64);
        let mut cur_sf = 1.0_f64;

        let baseline = hit_test_physical(Some(tile_b), cursor_phys.0, cursor_phys.1, cur_sf)
            .expect("baseline 1x hit");
        assert_eq!(baseline.device_id, "phone-b");
        assert!(baseline.in_screen);

        for next_sf in [1.5_f64, 2.0, 1.5, 1.0] {
            cursor_phys = rescale_cursor_physical(cursor_phys, cur_sf, next_sf);
            cur_sf = next_sf;
            let hit = hit_test_physical(Some(tile_b), cursor_phys.0, cursor_phys.1, cur_sf)
                .expect("post-dpi hit");
            assert_eq!(hit.device_id, baseline.device_id);
            assert_eq!(hit.in_screen, baseline.in_screen);
            assert!((hit.device_x - baseline.device_x).abs() <= 1);
            assert!((hit.device_y - baseline.device_y).abs() <= 1);
        }
    }

    #[test]
    fn approval_pill_click_routes_strictly_to_owning_window_and_never_leaks_tap() {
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

        let snap1 = make_tile_snapshot("ios:phone-1", Some(pending.clone()));
        let snap2 = make_tile_snapshot("ios:phone-2", None);
        let (_, _, wl1) = single_phone_layout("ios:phone-1", 1170, 2532);
        let (_, _, wl2) = single_phone_layout("ios:phone-2", 1170, 2532);
        let tile1 = wl1.tile.as_ref().expect("tile1");
        let tile2 = wl2.tile.as_ref().expect("tile2");

        let (ax, ay) = tile1.approval_approve_center();
        assert!(tile1.contains_rounded_screen(ax, ay));
        assert_eq!(
            route_approval_pill_click(Some(&snap1), Some(tile1), ax, ay, now),
            Some(ApprovalClickOutcome::Approve {
                device_id: "ios:phone-1".to_string(),
                approval_id,
            })
        );
        assert_eq!(
            resolve_cursor_state_with_approvals(
                wl1.tile_slice(),
                None,
                None,
                &["ios:phone-1"],
                ax,
                ay
            ),
            CursorState::ApprovalButton
        );

        let (dx, dy) = tile1.approval_dismiss_center();
        assert_eq!(
            route_approval_pill_click(Some(&snap1), Some(tile1), dx, dy, now),
            Some(ApprovalClickOutcome::Dismiss {
                device_id: "ios:phone-1".to_string(),
                approval_id,
            })
        );

        let body_x = tile1.approval_pill_rect.x + tile1.approval_pill_rect.h * 0.5;
        let body_y = tile1.approval_pill_rect.y + tile1.approval_pill_rect.h * 0.5;
        assert_eq!(
            route_approval_pill_click(Some(&snap1), Some(tile1), body_x, body_y, now),
            Some(ApprovalClickOutcome::Consumed {
                device_id: "ios:phone-1".to_string(),
            })
        );

        // Phone 2 window (NO pending approval) is completely unaffected!
        let (ax2, ay2) = tile2.approval_approve_center();
        assert_eq!(
            route_approval_pill_click(Some(&snap2), Some(tile2), ax2, ay2, now),
            None
        );

        // After TTL expiry, clicks pass through cleanly to phone-1.
        assert_eq!(
            route_approval_pill_click(Some(&snap1), Some(tile1), ax, ay, pending.expires_at_ms),
            None
        );
    }

    #[test]
    fn approval_keyboard_shortcuts_route_strictly_to_focused_window_and_respect_ttl() {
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
        let snap1 = make_tile_snapshot("ios:phone-1", None);
        let snap2 = make_tile_snapshot("ios:phone-2", Some(p2.clone()));

        let cmd = ModifiersState::SUPER;
        let ctrl = ModifiersState::CONTROL;
        let none = ModifiersState::empty();

        let f1 = active_pending_approval_for_window(Some(&snap1), now);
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

        let f2 = active_pending_approval_for_window(Some(&snap2), now);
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

        let f2_expired = active_pending_approval_for_window(Some(&snap2), p2.expires_at_ms);
        assert!(f2_expired.is_none());
    }

    #[test]
    fn os_cursor_visibility_state_machine_restores_on_every_exit_without_redundant_calls() {
        let now = 10_000_000u64;
        let (_, _, wl) = single_phone_layout("android:1", 1080, 2400);
        let tile = wl.tile.as_ref().expect("tile");
        let chrome = &wl.chrome;
        let idle_snap = make_tile_snapshot("android:1", None);

        let center = (
            (tile.screen_rect.x + tile.screen_rect.w * 0.5) as f64 * 2.0,
            (tile.screen_rect.y + tile.screen_rect.h * 0.5) as f64 * 2.0,
        );
        let center_moved = (center.0 + 4.0, center.1 + 2.0);
        let header_close = (
            chrome.close_button.cx as f64 * 2.0,
            chrome.close_button.cy as f64 * 2.0,
        );
        let approve_pt = {
            let (ax, ay) = tile.approval_approve_center();
            (ax as f64 * 2.0, ay as f64 * 2.0)
        };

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

        // 0. Initial: visible, unfocused, no GPU SDF.
        let mut st = InteractionState::default();
        assert!(st.os_cursor_visible);
        assert_eq!(st.os_cursor_icon, CursorIcon::Default);

        // 1. Unfocused hover inside phone screen MUST NOT hide OS cursor.
        st.cursor_inside_window = true;
        let eff = st.sync_tile_and_cursor(Some(&idle_snap), &wl, center, 2.0, now);
        vis.record(eff);
        assert!(st.os_cursor_visible);
        assert_eq!(vis.counts(), (0, 0));

        // 2. Focus gained -> hides OS cursor ONCE, renders GPU SDF Hover circle.
        let eff = st.on_focus_gained(&wl, center, 2.0);
        vis.record(eff);
        assert!(!st.os_cursor_visible);
        assert_eq!(vis.counts(), (1, 0));
        assert_eq!(
            st.active_sdf_cursor(center, 2.0).map(|c| c.style),
            Some(TouchCursorStyle::Hover)
        );

        // 3. Moving inside screen redraws with ZERO extra hide calls.
        let eff = st.sync_tile_and_cursor(Some(&idle_snap), &wl, center_moved, 2.0, now);
        vis.record(eff);
        assert!(!st.os_cursor_visible);
        assert_eq!(vis.counts(), (1, 0));
        assert!(eff.request_redraw);

        // 4. AI ownership flip -> transitions to TouchBusy with ZERO extra hide calls.
        let mut busy_snap = make_tile_snapshot("android:1", None);
        busy_snap.owner = ControlOwner::Ai {
            lease_id: Uuid::new_v4(),
            actor: "agent".to_string(),
            acquired_at_ms: now,
        };
        let eff = st.sync_tile_and_cursor(Some(&busy_snap), &wl, center_moved, 2.0, now);
        vis.record(eff);
        assert_eq!(st.cursor_state, CursorState::TouchBusy);
        assert_eq!(vis.counts(), (1, 0));
        assert_eq!(
            st.active_sdf_cursor(center_moved, 2.0).map(|c| c.style),
            Some(TouchCursorStyle::Busy)
        );

        // 5. Entering external top outer header -> restores OS arrow cursor ONCE!
        let eff = st.sync_tile_and_cursor(Some(&idle_snap), &wl, header_close, 2.0, now);
        vis.record(eff);
        assert!(st.os_cursor_visible);
        assert_eq!(st.os_cursor_icon, CursorIcon::Default);
        assert_eq!(vis.counts(), (1, 1));
        assert!(st.active_sdf_cursor(header_close, 2.0).is_none());

        // 6. Re-enter screen -> CursorLeft restores OS cursor cleanly (and duplicate is no-op).
        let eff = st.sync_tile_and_cursor(Some(&idle_snap), &wl, center, 2.0, now);
        vis.record(eff);
        assert_eq!(vis.counts(), (2, 1));

        let (_, eff) = st.on_cursor_left(center, Instant::now());
        vis.record(eff);
        assert!(st.os_cursor_visible);
        assert_eq!(vis.counts(), (2, 2));

        let (_, eff_dup) = st.on_cursor_left(center, Instant::now());
        vis.record(eff_dup);
        assert_eq!(vis.counts(), (2, 2));

        // 7. Re-enter screen -> FocusLost restores OS cursor cleanly.
        st.cursor_inside_window = true;
        let eff = st.sync_tile_and_cursor(Some(&idle_snap), &wl, center, 2.0, now);
        vis.record(eff);
        assert_eq!(vis.counts(), (3, 2));

        let (_, _, eff) = st.on_focus_lost(Some(tile), center, 2.0, Instant::now());
        vis.record(eff);
        assert!(st.os_cursor_visible);
        assert_eq!(vis.counts(), (3, 3));

        // 8. Refocus + approval pill appears under stationary cursor -> restores OS Pointer!
        st.cursor_inside_window = true;
        let eff = st.on_focus_gained(&wl, approve_pt, 2.0);
        vis.record(eff);
        assert_eq!(vis.counts(), (4, 3));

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
        let approval_snap = make_tile_snapshot("android:1", Some(pending));
        let eff = st.sync_tile_and_cursor(Some(&approval_snap), &wl, approve_pt, 2.0, now);
        vis.record(eff);
        assert!(st.os_cursor_visible);
        assert_eq!(st.os_cursor_icon, CursorIcon::Pointer);
        assert_eq!(vis.counts(), (4, 4));

        // 9. Placeholder transition (`snap == None`) & shutdown ALWAYS restore OS cursor cleanly!
        let eff = st.sync_tile_and_cursor(Some(&idle_snap), &wl, center, 2.0, now);
        vis.record(eff);
        assert_eq!(vis.counts(), (5, 4));

        let empty_wl = compute_window_layout(346.0, 720.0, None);
        let eff = st.sync_tile_and_cursor(None, &empty_wl, center, 2.0, now);
        vis.record(eff);
        assert!(st.os_cursor_visible);
        assert_eq!(st.os_cursor_icon, CursorIcon::Default);
        assert_eq!(vis.counts(), (5, 5));

        let eff = st.sync_tile_and_cursor(Some(&idle_snap), &wl, center, 2.0, now);
        vis.record(eff);
        assert_eq!(vis.counts(), (6, 5));

        let eff = st.on_shutdown(center);
        vis.record(eff);
        assert!(st.os_cursor_visible);
        assert_eq!(vis.counts(), (6, 6));

        let eff_dup = st.on_shutdown(center);
        vis.record(eff_dup);
        assert_eq!(vis.counts(), (6, 6));
    }

    #[test]
    fn reset_for_placeholder_returns_os_cursor_restore_effects_when_hidden() {
        let now = 12_000_000u64;
        let t0 = Instant::now();
        let (_, _, wl) = single_phone_layout("ios:phone-1", 1170, 2532);
        let tile = wl.tile.as_ref().expect("tile");
        let snap = make_tile_snapshot("ios:phone-1", None);
        let center = (
            (tile.screen_rect.x + tile.screen_rect.w * 0.5) as f64 * 2.0,
            (tile.screen_rect.y + tile.screen_rect.h * 0.5) as f64 * 2.0,
        );

        let mut st = InteractionState {
            window_focused: true,
            cursor_inside_window: true,
            ..Default::default()
        };

        // Hover inside the live phone screen -> OS cursor is hidden and GPU SDF touch circle is active.
        let eff_enter = st.sync_tile_and_cursor(Some(&snap), &wl, center, 2.0, now);
        assert_eq!(eff_enter.set_os_cursor_visible, Some(false));
        assert!(!st.os_cursor_visible);
        assert_eq!(st.cursor_state, CursorState::TouchHover);
        assert!(st.active_sdf_cursor(center, 2.0).is_some());

        // Last phone physically unplugs while pointer is inside the phone screen:
        // reset_for_placeholder() MUST return CursorSyncEffects restoring the OS cursor and Default icon!
        let eff_reset = st.reset_for_placeholder(t0);
        assert_eq!(eff_reset.set_os_cursor_visible, Some(true));
        assert_eq!(eff_reset.set_os_cursor_icon, Some(CursorIcon::Default));
        assert!(eff_reset.request_redraw);
        assert!(st.os_cursor_visible);
        assert_eq!(st.os_cursor_icon, CursorIcon::Default);
        assert_eq!(st.cursor_state, CursorState::Outside);
        assert!(st.active_sdf_cursor(center, 2.0).is_none());

        // Calling reset_for_placeholder() again while already restored is an idempotent no-op.
        assert_eq!(st.reset_for_placeholder(t0), CursorSyncEffects::default());
    }

    #[test]
    fn top_header_hover_drives_single_frame_bloom_and_retract_with_zero_idle_bezel() {
        use crate::layout::{
            BEZEL_PAD, FRAME_PAD, OUTER_HEADER_HEIGHT, OUTER_SHELL_MARGIN, OUTER_SHELL_TOP_RADIUS,
        };

        assert_eq!(BEZEL_PAD, 0.0);
        assert_eq!(FRAME_PAD, 6.0);
        assert_eq!(OUTER_SHELL_MARGIN, 6.0);
        let t0 = Instant::now();
        let now = 15_000_000u64;
        let (vw, vh, wl) = single_phone_layout("ios:15pro", 1179, 2556);
        let tile = wl.tile.as_ref().expect("phone tile");
        let tile_snap = make_tile_snapshot("ios:15pro", None);
        let chrome = &wl.chrome;

        // Stationary zero-bezel screen geometry: (6, 36, vw - 12, vh - 42), bezel_rect == screen_rect!
        assert!((tile.screen_rect.x - FRAME_PAD).abs() < 1e-4);
        assert!((tile.screen_rect.y - OUTER_HEADER_HEIGHT).abs() < 1e-4);
        assert!((tile.screen_rect.w - (vw - FRAME_PAD * 2.0)).abs() < 1e-4);
        assert!((tile.screen_rect.h - (vh - OUTER_HEADER_HEIGHT - FRAME_PAD)).abs() < 1e-4);
        assert_eq!(tile.bezel_rect, tile.screen_rect);
        assert_eq!(tile.bezel_radii, tile.screen_radii);

        let mut st = InteractionState {
            window_focused: true,
            cursor_inside_window: true,
            ..Default::default()
        };

        // 1. Idle (p == 0.0) -> frame collapses flush into screen_rect with alpha == 0.0 (zero black border!).
        assert_eq!(st.hover_chrome().alpha(), 0.0);
        let idle = chrome.unified_bezel_at(st.hover_chrome().alpha());
        assert_eq!(idle.rect, tile.screen_rect);
        assert_eq!(idle.radii, tile.screen_radii);

        // Clicking idle transparent 6pt left margin MUST be ignored (zero dark border in idle!).
        let left_margin_pt = (2.0_f64 * 2.0, (tile.screen_rect.y + 100.0) as f64 * 2.0);
        assert_eq!(
            route_pointer_press(Some(&tile_snap), &wl, 0.0, left_margin_pt, 2.0, now),
            PointerPressOutcome::Ignore
        );

        // 2. Hover strictly inside top 36pt header strip (`y = 35.0 < 36.0`) -> triggers smooth
        //    outward & upward single-frame bloom without touching any phone screen pixel!
        let header_edge_pt = (
            (tile.screen_rect.x + tile.screen_rect.w * 0.5) as f64 * 2.0,
            (OUTER_HEADER_HEIGHT - 1.0) as f64 * 2.0,
        );
        assert!(st.sync_hover_chrome(chrome, header_edge_pt, 2.0, t0));
        let (p_mid, anim_mid) = st.hover_chrome.advance(t0 + Duration::from_millis(40));
        assert!(anim_mid && p_mid > 0.0 && p_mid < 1.0);
        let mid = chrome.unified_bezel_at(p_mid);
        assert!(mid.rect.x > 0.0 && mid.rect.x < FRAME_PAD);
        assert!(mid.rect.y > 0.0 && mid.rect.y < OUTER_HEADER_HEIGHT);
        assert!(mid.rect.right() > tile.screen_rect.right() && mid.rect.right() < vw);
        assert!(mid.rect.bottom() > tile.screen_rect.bottom() && mid.rect.bottom() < vh);
        assert!(
            (mid.radii.bottom_left - (tile.screen_radii.bottom_left + FRAME_PAD * p_mid)).abs()
                < 1e-4
        );

        // 3. Settled at 160ms+ -> single unified frame spans exact (0, 0, vw, vh) with 12pt top
        //    corners and concentric `screen_bottom_r + 6.0pt` bottom corners!
        let (p_full, anim_full) = st.hover_chrome.advance(t0 + Duration::from_millis(200));
        assert_eq!(p_full, 1.0);
        assert!(!anim_full);
        let full = chrome.unified_bezel_at(p_full);
        assert_eq!(full.rect.x, 0.0);
        assert_eq!(full.rect.y, 0.0);
        assert!((full.rect.w - vw).abs() < 1e-4);
        assert!((full.rect.h - vh).abs() < 1e-4);
        assert!((full.radii.top_left - OUTER_SHELL_TOP_RADIUS).abs() < 1e-4);
        assert!(
            (full.radii.bottom_left - (tile.screen_radii.bottom_left + FRAME_PAD)).abs() < 1e-4
        );

        // Clicking revealed 6pt bloom frame drags the window cleanly!
        assert_eq!(
            route_pointer_press(Some(&tile_snap), &wl, 1.0, left_margin_pt, 2.0, now),
            PointerPressOutcome::DragWindow
        );

        // 4. Moving pointer down onto the exact topmost pixel of screen_rect (`y == 36.0`) smoothly
        //    retracts the bloom frame back to `p == 0.0`, restores the Retina SDF touch circle,
        //    AND clicking `y == 36.0` ALWAYS dispatches PhoneTouch!
        let top_screen_pt = (
            (tile.screen_rect.x + tile.screen_rect.w * 0.5) as f64 * 2.0,
            tile.screen_rect.y as f64 * 2.0,
        );
        assert_eq!(
            route_pointer_press(Some(&tile_snap), &wl, 1.0, top_screen_pt, 2.0, now),
            PointerPressOutcome::PhoneTouch {
                device_id: "ios:15pro".to_string(),
                device_x: 589,
                device_y: 0,
            }
        );
        assert!(st.sync_hover_chrome(chrome, top_screen_pt, 2.0, t0 + Duration::from_millis(210)));
        let _eff = st.sync_tile_and_cursor(Some(&tile_snap), &wl, top_screen_pt, 2.0, now);
        assert!(!st.os_cursor_visible);
        assert!(st.active_sdf_cursor(top_screen_pt, 2.0).is_some());

        let (p_retracted, anim_ret) = st.hover_chrome.advance(t0 + Duration::from_millis(420));
        assert_eq!(p_retracted, 0.0);
        assert!(!anim_ret);
        let retracted = chrome.unified_bezel_at(p_retracted);
        assert_eq!(retracted.rect, tile.screen_rect);
        assert_eq!(retracted.radii, tile.screen_radii);
    }

    #[test]
    fn click_focused_phone_then_hover_top_header_then_cursor_left_retracts_cleanly_to_zero_fill() {
        use crate::layout::OUTER_HEADER_HEIGHT;
        use crate::renderer::HOVER_FRAME_FILL_ALPHA;

        let t0 = Instant::now();
        let now = 20_000_000u64;
        let (_vw, _vh, wl) = single_phone_layout("android:oppo", 1080, 2400);
        let tile = wl.tile.as_ref().expect("phone tile");
        let tile_snap = make_tile_snapshot("android:oppo", None);
        let chrome = &wl.chrome;

        let mut st = InteractionState {
            window_focused: true,
            cursor_inside_window: true,
            ..Default::default()
        };

        // 1. User clicks inside the phone screen (focusing the window).
        let center_pt = (
            (tile.screen_rect.x + tile.screen_rect.w * 0.5) as f64 * 2.0,
            (tile.screen_rect.y + tile.screen_rect.h * 0.5) as f64 * 2.0,
        );
        assert!(matches!(
            route_pointer_press(Some(&tile_snap), &wl, 0.0, center_pt, 2.0, now),
            PointerPressOutcome::PhoneTouch { .. }
        ));

        // 2. User moves cursor into top 36pt header -> reveals dark bloom frame.
        let header_pt = (
            (tile.screen_rect.x + tile.screen_rect.w * 0.5) as f64 * 2.0,
            (OUTER_HEADER_HEIGHT * 0.5) as f64 * 2.0,
        );
        assert!(st.sync_hover_chrome(chrome, header_pt, 2.0, t0));
        let (p_revealed, _) = st.hover_chrome.advance(t0 + Duration::from_millis(200));
        assert_eq!(p_revealed, 1.0);
        assert!(st.hover_chrome.target_revealed());

        // 3. User swiftly moves cursor out of the top/side of the window (`WindowEvent::CursorLeft`).
        let t_leave = t0 + Duration::from_millis(210);
        let (needs_chrome_redraw, effects) = st.on_cursor_left(header_pt, t_leave);
        assert!(
            needs_chrome_redraw,
            "CursorLeft MUST schedule chrome hide redraw"
        );
        assert!(!st.cursor_inside_window);
        assert!(!st.hover_chrome.target_revealed());
        assert!(st.os_cursor_visible);
        let _ = effects;

        // 4. Animation advances cleanly all the way down to alpha == 0.0 (zero dark background left!).
        let (p_mid, anim_mid) = st.hover_chrome.advance(t_leave + Duration::from_millis(60));
        assert!(anim_mid && p_mid > 0.0 && p_mid < 1.0);
        let (p_end, anim_end) = st
            .hover_chrome
            .advance(t_leave + Duration::from_millis(220));
        assert_eq!(p_end, 0.0);
        assert!(!anim_end);
        assert_eq!(HOVER_FRAME_FILL_ALPHA * p_end, 0.0);
        assert_eq!(chrome.unified_bezel_at(p_end).rect, tile.screen_rect);
    }

    #[test]
    fn per_window_pin_toggle_state_machine_is_strictly_independent() {
        let mut coord: MultiWindowCoordinator<u32> = MultiWindowCoordinator::default();
        coord.open_placeholder(1);
        let mut next_id = 2u32;
        coord.reconcile(&["ios:phone-a", "android:phone-b"], || {
            let id = next_id;
            next_id += 1;
            id
        });
        assert_eq!(coord.windows.len(), 2);

        // Both windows start unpinned (WindowLevel::Normal).
        assert!(!coord.windows[&1].input.is_pinned());
        assert!(!coord.windows[&2].input.is_pinned());

        // Toggle Window 1 -> pinned; Window 2 remains completely unaffected!
        assert!(coord.windows.get_mut(&1).unwrap().input.toggle_pinned());
        assert!(coord.windows[&1].input.is_pinned());
        assert!(!coord.windows[&2].input.is_pinned());

        // Toggle Window 1 again -> unpinned; Window 2 still unpinned.
        assert!(!coord.windows.get_mut(&1).unwrap().input.toggle_pinned());
        assert!(!coord.windows[&1].input.is_pinned());
        assert!(!coord.windows[&2].input.is_pinned());
    }

    #[test]
    fn reset_for_placeholder_clears_pinned_state_and_does_not_leak_to_next_phone() {
        let now = Instant::now();
        let mut st = InteractionState::default();
        assert!(st.toggle_pinned());
        assert!(st.is_pinned());
        let _ = st.reset_for_placeholder(now);
        assert!(
            !st.is_pinned(),
            "reset_for_placeholder MUST clear pinned=false"
        );

        // End-to-end coordinator check: pin phone A, unplug all phones -> placeholder clears pin,
        // then plug in phone B -> newly bound window starts unpinned.
        let mut coord: MultiWindowCoordinator<u32> = MultiWindowCoordinator::default();
        coord.open_placeholder(1);
        let mut next_id = 2u32;
        coord.reconcile(&["ios:phone-a"], || {
            let id = next_id;
            next_id += 1;
            id
        });
        assert!(coord.windows.get_mut(&1).unwrap().input.toggle_pinned());
        assert!(coord.windows[&1].input.is_pinned());

        let unplug_plan = coord.reconcile(&[], || {
            let id = next_id;
            next_id += 1;
            id
        });
        assert_eq!(unplug_plan.reset_to_placeholder, Some(1));
        assert_eq!(coord.windows[&1].device_id, None);
        assert!(
            !coord.windows[&1].input.is_pinned(),
            "unplugging all phones must not leak AlwaysOnTop pin to placeholder"
        );

        let replug_plan = coord.reconcile(&["android:phone-b"], || {
            let id = next_id;
            next_id += 1;
            id
        });
        assert_eq!(
            replug_plan.bind_placeholder,
            Some((1, "android:phone-b".to_string()))
        );
        assert!(
            !coord.windows[&1].input.is_pinned(),
            "next newly bound phone must not inherit previous phone's pin state"
        );
    }

    #[test]
    fn top_right_nav_hover_updates_only_on_change_and_clears_on_leave_blur_and_resize() {
        let t0 = Instant::now();
        let (_vw, _vh, wl) = single_phone_layout("ios:12pro", 1170, 2532);
        let chrome = &wl.chrome;
        let center_phys = |r: crate::layout::Rect| {
            (
                (r.x + r.w * 0.5) as f64 * 2.0,
                (r.y + r.h * 0.5) as f64 * 2.0,
            )
        };

        let mut st = InteractionState {
            window_focused: true,
            cursor_inside_window: true,
            ..Default::default()
        };

        // 1. Enter AppSwitch button -> reveals header + sets hovered_nav_button = Some(AppSwitch).
        let app_pt = center_phys(chrome.app_switch_button);
        assert!(st.sync_hover_chrome(chrome, app_pt, 2.0, t0));
        assert_eq!(st.hovered_nav_button(), Some(TopNavButton::AppSwitch));
        let _ = st.hover_chrome.advance(t0 + Duration::from_millis(200));

        // Moving slightly within the SAME AppSwitch button triggers ZERO redundant redraw!
        let app_pt_nudged = (app_pt.0 + 2.0, app_pt.1 - 2.0);
        assert!(!st.sync_hover_chrome(chrome, app_pt_nudged, 2.0, t0 + Duration::from_millis(210)));
        assert_eq!(st.hovered_nav_button(), Some(TopNavButton::AppSwitch));

        // Moving to Home -> triggers redraw and updates hovered_nav_button.
        let home_pt = center_phys(chrome.home_button);
        assert!(st.sync_hover_chrome(chrome, home_pt, 2.0, t0 + Duration::from_millis(220)));
        assert_eq!(st.hovered_nav_button(), Some(TopNavButton::Home));

        // Moving to Back -> triggers redraw and updates hovered_nav_button.
        let back_pt = center_phys(chrome.back_button);
        assert!(st.sync_hover_chrome(chrome, back_pt, 2.0, t0 + Duration::from_millis(230)));
        assert_eq!(st.hovered_nav_button(), Some(TopNavButton::Back));

        // Resized / ScaleFactorChanged -> clears hovered_nav_button cleanly.
        assert!(st.on_geometry_changed());
        assert_eq!(st.hovered_nav_button(), None);
        assert!(!st.on_geometry_changed());

        // Hover again then CursorLeft -> clears hovered_nav_button & schedules chrome redraw.
        assert!(st.sync_hover_chrome(chrome, home_pt, 2.0, t0 + Duration::from_millis(240)));
        assert_eq!(st.hovered_nav_button(), Some(TopNavButton::Home));
        let (needs_redraw, _effects) = st.on_cursor_left(home_pt, t0 + Duration::from_millis(250));
        assert!(needs_redraw);
        assert_eq!(st.hovered_nav_button(), None);

        // Hover again then Focused(false) -> clears hovered_nav_button cleanly.
        st.cursor_inside_window = true;
        st.window_focused = true;
        assert!(st.sync_hover_chrome(chrome, app_pt, 2.0, t0 + Duration::from_millis(260)));
        assert_eq!(st.hovered_nav_button(), Some(TopNavButton::AppSwitch));
        let (_up, had_hover, _eff) = st.on_focus_lost(
            wl.tile.as_ref(),
            app_pt,
            2.0,
            t0 + Duration::from_millis(270),
        );
        assert!(had_hover);
        assert_eq!(st.hovered_nav_button(), None);
    }

    #[test]
    fn unfocused_first_click_and_header_alpha_gate_and_nav_press_feedback() {
        let now = 30_000_000u64;
        let t0 = Instant::now();
        let (_vw, _vh, wl) = single_phone_layout("android:oppo", 1080, 2400);
        let tile = wl.tile.as_ref().expect("tile");
        let chrome = &wl.chrome;
        let tile_snap = make_tile_snapshot("android:oppo", None);

        // 1. Unfocused first click inside phone screen -> immediately focuses & delivers PhoneTouch!
        let mut st = InteractionState::default();
        assert!(!st.window_focused);
        assert!(!st.cursor_inside_window);
        let app_icon_phys = (
            (tile.screen_rect.x + tile.screen_rect.w * 0.5) as f64 * 2.0,
            (tile.screen_rect.y + tile.screen_rect.h * 0.5) as f64 * 2.0,
        );
        st.on_pointer_press_focus();
        assert!(st.window_focused);
        assert!(st.cursor_inside_window);
        assert!(matches!(
            route_pointer_press(Some(&tile_snap), &wl, 0.0, app_icon_phys, 2.0, now),
            PointerPressOutcome::PhoneTouch { ref device_id, .. } if device_id == "android:oppo"
        ));

        // 2. Blind click on INVISIBLE idle top bar (alpha <= 0.15) NEVER misfires Close or NavButton!
        let close_phys = (
            chrome.close_button.cx as f64 * 2.0,
            chrome.close_button.cy as f64 * 2.0,
        );
        let back_phys = (
            (chrome.back_button.x + chrome.back_button.w * 0.5) as f64 * 2.0,
            (chrome.back_button.y + chrome.back_button.h * 0.5) as f64 * 2.0,
        );
        for &alpha in &[0.0_f32, 0.10_f32, HEADER_INTERACTIVE_MIN_ALPHA] {
            assert_eq!(
                route_pointer_press(Some(&tile_snap), &wl, alpha, close_phys, 2.0, now),
                PointerPressOutcome::Ignore,
                "blind click at alpha={alpha} must not close window"
            );
            assert_eq!(
                route_pointer_press(Some(&tile_snap), &wl, alpha, back_phys, 2.0, now),
                PointerPressOutcome::Ignore,
                "blind click at alpha={alpha} must not trigger invisible Back button"
            );
        }

        // 3. Mid-reveal click (alpha = 0.25, ~15ms into 160ms bloom) fires NavButton immediately
        //    and activates crisp 130ms visual press feedback that expires cleanly!
        assert_eq!(
            route_pointer_press(Some(&tile_snap), &wl, 0.25, back_phys, 2.0, now),
            PointerPressOutcome::NavButton {
                device_id: "android:oppo".to_string(),
                button: TopNavButton::Back,
            }
        );
        st.on_nav_button_pressed(TopNavButton::Back, t0);
        assert_eq!(
            st.active_pressed_nav_button(t0 + Duration::from_millis(40)),
            Some(TopNavButton::Back)
        );
        assert!(st.next_timer_deadline().is_some());
        assert!(!st.prune_expired_nav_press(t0 + Duration::from_millis(40)));
        assert!(
            st.prune_expired_nav_press(t0 + Duration::from_millis(NAV_BUTTON_PRESS_FLASH_MS + 1))
        );
        assert_eq!(
            st.active_pressed_nav_button(t0 + Duration::from_millis(NAV_BUTTON_PRESS_FLASH_MS + 1)),
            None
        );
        assert!(st.next_timer_deadline().is_none());
    }

    #[test]
    fn drag_pointer_move_coalesces_to_60hz_and_flushes_latest_coordinate() {
        let t0 = Instant::now();
        let mut st = InteractionState::default();
        st.begin_drag(100, 200, t0);

        // Rapid 120Hz sub-16ms moves are buffered (coalesced) instead of flooding WS.
        assert_eq!(
            st.on_drag_move(110, 200, t0 + Duration::from_millis(4)),
            None
        );
        assert_eq!(
            st.on_drag_move(125, 205, t0 + Duration::from_millis(8)),
            None
        );
        assert_eq!(
            st.on_drag_move(140, 210, t0 + Duration::from_millis(12)),
            None
        );
        // Timer deadline is scheduled for exact 16ms flush without busy polling.
        assert!(st.next_timer_deadline().is_some());
        assert_eq!(st.flush_due_drag_move(t0 + Duration::from_millis(14)), None);

        // Once 16ms elapses, flush delivers the exact LATEST coordinate (140, 210)!
        assert_eq!(
            st.flush_due_drag_move(t0 + POINTER_MOVE_COALESCE_INTERVAL),
            Some((140, 210))
        );
        assert!(st.next_timer_deadline().is_none());

        // Subsequent move after >=16ms sends immediately.
        assert_eq!(
            st.on_drag_move(180, 240, t0 + POINTER_MOVE_COALESCE_INTERVAL * 2),
            Some((180, 240))
        );
        // Sub-2px micro-jitter is ignored even after 16ms.
        assert_eq!(
            st.on_drag_move(181, 240, t0 + POINTER_MOVE_COALESCE_INTERVAL * 4),
            None
        );
    }

    #[test]
    fn multi_notch_discrete_wheel_coalesces_into_one_smooth_settled_drag() {
        let (_, _, wl) = single_phone_layout("android:oppo", 1080, 2400);
        let tile = wl.tile.as_ref().expect("tile");
        let cx = tile.screen_rect.x + tile.screen_rect.w * 0.5;
        let cy = tile.screen_rect.y + tile.screen_rect.h * 0.5;
        let t0 = Instant::now();
        let mut sc = ContinuousScrollState::default();
        let mut events: Vec<HumanInputEvent> = Vec::new();

        // 3 rapid discrete wheel notches (-1.0 each, vertical scroll down feed) within 80ms.
        for i in 0..3u64 {
            let now = t0 + Duration::from_millis(i * 40);
            events.extend(
                sc.on_wheel_event(
                    tile,
                    cx,
                    cy,
                    MouseScrollDelta::LineDelta(0.0, -1.0),
                    2.0,
                    TouchPhase::Moved,
                    false,
                    now,
                )
                .into_iter()
                .map(|(_, e)| e),
            );
            // Advance intermediate 16ms tick between notches.
            events.extend(
                sc.tick(now + POINTER_MOVE_COALESCE_INTERVAL)
                    .into_iter()
                    .map(|(_, e)| e),
            );
        }
        assert!(sc.is_pointer_down());

        // Step event-loop timer ticks until the settled PointerUp fires.
        let mut cursor_t = t0 + Duration::from_millis(100);
        let mut released = false;
        for _ in 0..40 {
            let Some(deadline) = sc.next_deadline() else {
                released = true;
                break;
            };
            cursor_t = cursor_t.max(deadline);
            let tick_evs = sc.tick(cursor_t);
            events.extend(tick_evs.into_iter().map(|(_, e)| e));
            if !sc.is_pointer_down() {
                released = true;
                break;
            }
        }
        assert!(
            released,
            "wheel gesture must release cleanly after settling"
        );

        let down_count = events
            .iter()
            .filter(|e| matches!(e, HumanInputEvent::PointerDown { .. }))
            .count();
        let move_count = events
            .iter()
            .filter(|e| matches!(e, HumanInputEvent::PointerMove { .. }))
            .count();
        let up_count = events
            .iter()
            .filter(|e| matches!(e, HumanInputEvent::PointerUp { .. }))
            .count();
        assert_eq!(down_count, 1, "multi-notch wheel must stay ONE gesture");
        assert!(
            move_count >= 4,
            "wheel must ease smoothly across multiple steps"
        );
        assert_eq!(up_count, 1, "wheel must emit ONE settled PointerUp");

        let (_, expected_dy_one) = wheel_line_delta_to_device(tile, 0.0, -1.0);
        assert!(
            (expected_dy_one.abs() - 2399.0 * WHEEL_NOTCH_SCREEN_FRACTION).abs() <= 1.0,
            "single notch should be ~10% of phone screen height"
        );
        let y_start = match events.first().unwrap() {
            HumanInputEvent::PointerDown { y, .. } => *y,
            other => panic!("expected PointerDown first, got {other:?}"),
        };
        let y_end = match events.last().unwrap() {
            HumanInputEvent::PointerUp { y, .. } => *y,
            other => panic!("expected PointerUp last, got {other:?}"),
        };
        assert!(
            ((y_end - y_start) as f64 - expected_dy_one * 3.0).abs() <= 3.0,
            "3 notches must advance ~30% of screen height cleanly"
        );
        // Ensure release occurred after WHEEL_DEBOUNCE_DURATION + WHEEL_SETTLE_PAUSE settling.
        assert!(cursor_t >= t0 + Duration::from_millis(80) + WHEEL_DEBOUNCE_DURATION);
        let _ = WHEEL_SETTLE_PAUSE;
    }

    #[test]
    fn phone_touch_preemption_closes_active_scroll_synchronously_before_pointer_down() {
        let (_, _, wl) = single_phone_layout("android:oppo", 1080, 2400);
        let tile = wl.tile.as_ref().expect("tile");
        let cx = tile.screen_rect.x + tile.screen_rect.w * 0.5;
        let cy = tile.screen_rect.y + tile.screen_rect.h * 0.5;
        let t0 = Instant::now();
        let mut st = InteractionState::default();
        let mut recorded: Vec<HumanInputEvent> = Vec::new();

        recorded.extend(
            st.on_wheel_scroll(
                tile,
                cx,
                cy,
                MouseScrollDelta::PixelDelta(PhysicalPosition::new(-40.0, 0.0)),
                2.0,
                TouchPhase::Started,
                false,
                t0,
            )
            .into_iter()
            .map(|(_, e)| e),
        );
        assert!(st.scroll.is_pointer_down());

        // Preempt synchronously with a left click (PhoneTouch): PointerUp MUST precede PointerDown!
        let scroll_up = st
            .cancel_active_scroll()
            .expect("active scroll must emit PointerUp on PhoneTouch takeover");
        recorded.push(scroll_up.1);
        st.begin_drag(200, 300, t0 + Duration::from_millis(10));
        recorded.push(HumanInputEvent::PointerDown { x: 200, y: 300 });

        // Subsequent scroll ticks while dragging or timer ticks emit ZERO delayed events!
        assert!(
            st.on_wheel_scroll(
                tile,
                cx,
                cy,
                MouseScrollDelta::PixelDelta(PhysicalPosition::new(-40.0, 0.0)),
                2.0,
                TouchPhase::Moved,
                false,
                t0 + Duration::from_millis(20),
            )
            .is_empty()
        );
        assert!(st.tick_scroll(t0 + Duration::from_millis(500)).is_empty());

        let last = recorded.len() - 1;
        assert_eq!(
            recorded[last],
            HumanInputEvent::PointerDown { x: 200, y: 300 }
        );
        assert!(matches!(
            recorded[last - 1],
            HumanInputEvent::PointerUp { .. }
        ));
    }

    #[test]
    fn idle_timeout_and_focus_loss_release_active_trackpad_touch_with_zero_stuck_finger() {
        let (_, _, wl) = single_phone_layout("android:oppo", 1080, 2400);
        let tile = wl.tile.as_ref().expect("tile");
        let cx = tile.screen_rect.x + tile.screen_rect.w * 0.5;
        let cy = tile.screen_rect.y + tile.screen_rect.h * 0.5;
        let t0 = Instant::now();

        // Case 1: OS drops TouchPhase::Ended -> 250ms idle safety timeout emits PointerUp.
        let mut st = InteractionState::default();
        let _ = st.on_wheel_scroll(
            tile,
            cx,
            cy,
            MouseScrollDelta::PixelDelta(PhysicalPosition::new(-30.0, 0.0)),
            2.0,
            TouchPhase::Started,
            false,
            t0,
        );
        assert!(st.next_timer_deadline().is_some());
        assert!(
            st.tick_scroll(t0 + Duration::from_millis(100)).is_empty(),
            "must stay down before 250ms safety timeout"
        );
        let timed_out = st.tick_scroll(t0 + SCROLL_IDLE_SAFETY_TIMEOUT);
        assert!(
            matches!(
                timed_out.last(),
                Some((dev, HumanInputEvent::PointerUp { .. })) if dev == "android:oppo"
            ),
            "250ms idle timeout must emit PointerUp so finger never gets stuck"
        );
        assert!(!st.scroll.is_pointer_down());

        // Case 2: Window focus loss while trackpad touch is down emits PointerUp.
        let _ = st.on_wheel_scroll(
            tile,
            cx,
            cy,
            MouseScrollDelta::PixelDelta(PhysicalPosition::new(-30.0, 0.0)),
            2.0,
            TouchPhase::Started,
            false,
            t0 + Duration::from_millis(300),
        );
        let (up, _, _) = st.on_focus_lost(
            Some(tile),
            (cx as f64 * 2.0, cy as f64 * 2.0),
            2.0,
            t0 + Duration::from_millis(320),
        );
        assert!(matches!(
            up,
            Some((ref dev, HumanInputEvent::PointerUp { .. })) if dev == "android:oppo"
        ));
        assert!(!st.scroll.is_pointer_down());
    }

    #[test]
    fn finish_drag_flushes_fast_flick_final_move_without_zero_ms_spike() {
        let t0 = Instant::now();
        let mut st = InteractionState::default();

        // Fast 10ms flick where PointerMove was buffered under 16ms coalesce interval:
        // finish_drag MUST flush final PointerMove so Android recognizes the swipe.
        st.begin_drag(500, 1200, t0);
        assert_eq!(
            st.on_drag_move(560, 1200, t0 + Duration::from_millis(6)),
            None
        );
        let (final_move, was_dragging) = st.finish_drag(610, 1200, t0 + Duration::from_millis(10));
        assert!(was_dragging);
        assert_eq!(final_move, Some((610, 1200)));

        // Stationary tap (<2px movement) emits NO redundant PointerMove.
        st.begin_drag(500, 1200, t0 + Duration::from_millis(50));
        let (tap_move, was_dragging_tap) =
            st.finish_drag(501, 1200, t0 + Duration::from_millis(80));
        assert!(was_dragging_tap);
        assert_eq!(tap_move, None);

        // Sub-2ms release after a just-sent move skips redundant 0ms-dt move.
        st.begin_drag(500, 1200, t0 + Duration::from_millis(100));
        assert_eq!(
            st.on_drag_move(540, 1200, t0 + Duration::from_millis(120)),
            Some((540, 1200))
        );
        let (too_soon_move, _) = st.finish_drag(550, 1200, t0 + Duration::from_millis(121));
        assert_eq!(too_soon_move, None);
    }

    #[test]
    fn ime_commit_sanitization_preserves_cjk_and_emoji_and_strips_control_chars() {
        assert_eq!(
            sanitize_ime_commit_text("你好世界🚀"),
            Some("你好世界🚀".to_string())
        );
        assert_eq!(
            sanitize_ime_commit_text("こんにちは"),
            Some("こんにちは".to_string())
        );
        assert_eq!(
            sanitize_ime_commit_text("a\0b\x07\u{F700}c"),
            Some("abc".to_string())
        );
        assert_eq!(sanitize_ime_commit_text(""), None);
        assert_eq!(sanitize_ime_commit_text("\0\x01\u{F701}"), None);
    }

    #[test]
    fn hotplug_swap_old_iphone_offline_to_new_usb_iphone_ready_transitions_cleanly() {
        let mut next_wid: u32 = 1;
        let mut alloc = || {
            let id = next_wid;
            next_wid += 1;
            id
        };
        let mut coord = MultiWindowCoordinator::<u32>::default();
        coord.open_placeholder(alloc()); // wid 1

        // 1. iPhone A (iPhone 12 Pro) connects first -> binds placeholder wid 1.
        let p1 = coord.reconcile(&["ios:00008101-000D0D9622B9003A"], &mut alloc);
        assert_eq!(
            p1.bind_placeholder,
            Some((1, "ios:00008101-000D0D9622B9003A".to_string()))
        );
        assert!(p1.spawn_devices.is_empty());
        assert!(p1.close_windows.is_empty());

        // 2. Same-poll swap: iPhone A goes offline and new USB iPhone B (iPhone 8 Plus) becomes ready.
        //    Old window wid 1 MUST close and new window wid 2 MUST spawn for iPhone B (never stuck!).
        let p2 = coord.reconcile(
            &["ios:c0242e3e55435f344b5e933ce3dc67988e07d4e0"],
            &mut alloc,
        );
        assert_eq!(
            p2.spawn_devices,
            vec!["ios:c0242e3e55435f344b5e933ce3dc67988e07d4e0".to_string()]
        );
        assert_eq!(p2.close_windows, vec![1]);
        assert_eq!(coord.windows.len(), 1);
        assert_eq!(
            coord.windows.get(&2).and_then(|w| w.device_id.as_deref()),
            Some("ios:c0242e3e55435f344b5e933ce3dc67988e07d4e0")
        );

        // 3. Two-step swap: unplug iPhone B -> transitions wid 2 to placeholder; then plug iPhone A
        //    and iPhone B simultaneously -> binds placeholder wid 2 + spawns independent wid 3!
        let p3 = coord.reconcile(&[], &mut alloc);
        assert_eq!(p3.reset_to_placeholder, Some(2));
        assert_eq!(
            coord.windows.get(&2).and_then(|w| w.device_id.as_deref()),
            None
        );

        let p4 = coord.reconcile(
            &[
                "ios:c0242e3e55435f344b5e933ce3dc67988e07d4e0",
                "ios:00008101-000D0D9622B9003A",
            ],
            &mut alloc,
        );
        assert_eq!(
            p4.bind_placeholder,
            Some((
                2,
                "ios:c0242e3e55435f344b5e933ce3dc67988e07d4e0".to_string()
            ))
        );
        assert_eq!(
            p4.spawn_devices,
            vec!["ios:00008101-000D0D9622B9003A".to_string()]
        );
        assert_eq!(coord.windows.len(), 2);
    }

    #[test]
    fn physical_key_shortcuts_work_under_latin_chinese_ime_and_non_latin_layouts() {
        use winit::keyboard::{KeyCode, NativeKey, PhysicalKey};

        let cmd = ModifiersState::SUPER;
        let ctrl = ModifiersState::CONTROL;
        let cases = [
            (
                KeyCode::KeyA,
                "a",
                "ф",
                "\x01",
                KeyDispatchAction::SendKey("SelectAll"),
            ),
            (
                KeyCode::KeyC,
                "c",
                "с",
                "\x03",
                KeyDispatchAction::SendKey("Copy"),
            ),
            (
                KeyCode::KeyV,
                "v",
                "м",
                "\x16",
                KeyDispatchAction::PasteClipboard,
            ),
            (
                KeyCode::KeyX,
                "x",
                "ч",
                "\x18",
                KeyDispatchAction::SendKey("Cut"),
            ),
            (
                KeyCode::KeyZ,
                "z",
                "я",
                "\x1a",
                KeyDispatchAction::SendKey("Undo"),
            ),
        ];

        for mods in [cmd, ctrl] {
            for (code, latin, non_latin, ctrl_char, expected) in &cases {
                let phys = Some(PhysicalKey::Code(*code));
                // 1. Standard Latin logical key
                assert_eq!(
                    resolve_key_action_with_physical(
                        &Key::Character((*latin).into()),
                        phys,
                        Some(latin),
                        mods,
                        ElementState::Pressed,
                    ),
                    *expected,
                    "Latin shortcut failed for {code:?}"
                );
                // 2. Non-Latin / Cyrillic / Zhuyin logical key falls back to physical keycode
                assert_eq!(
                    resolve_key_action_with_physical(
                        &Key::Character((*non_latin).into()),
                        phys,
                        Some(non_latin),
                        mods,
                        ElementState::Pressed,
                    ),
                    *expected,
                    "Non-Latin physical fallback failed for {code:?}"
                );
                // 3. Chinese IME full-width logical key falls back to physical keycode
                assert_eq!(
                    resolve_key_action_with_physical(
                        &Key::Character("，".into()),
                        phys,
                        Some("，"),
                        mods,
                        ElementState::Pressed,
                    ),
                    *expected,
                    "Chinese IME physical fallback failed for {code:?}"
                );
                // 4. Control-character logical key (e.g. Ctrl+C -> \x03) falls back to physical keycode
                assert_eq!(
                    resolve_key_action_with_physical(
                        &Key::Character((*ctrl_char).into()),
                        phys,
                        Some(ctrl_char),
                        mods,
                        ElementState::Pressed,
                    ),
                    *expected,
                    "Control-char physical fallback failed for {code:?}"
                );
                // 5. Unidentified logical key falls back to physical keycode
                assert_eq!(
                    resolve_key_action_with_physical(
                        &Key::Unidentified(NativeKey::Unidentified),
                        phys,
                        None,
                        mods,
                        ElementState::Pressed,
                    ),
                    *expected,
                    "Unidentified logical key physical fallback failed for {code:?}"
                );
            }

            // Distinct unmapped Latin letter on alternative Latin layouts (e.g. Dvorak physical
            // KeyV -> logical 'k') must NOT misfire PasteClipboard.
            assert_eq!(
                resolve_key_action_with_physical(
                    &Key::Character("k".into()),
                    Some(PhysicalKey::Code(KeyCode::KeyV)),
                    Some("k"),
                    mods,
                    ElementState::Pressed,
                ),
                KeyDispatchAction::None
            );

            // Cmd/Ctrl + NumpadEnter approves pending approval and is ignored when none pending.
            assert_eq!(
                resolve_key_action_with_physical_and_approval(
                    &Key::Unidentified(NativeKey::Unidentified),
                    Some(PhysicalKey::Code(KeyCode::NumpadEnter)),
                    None,
                    mods,
                    ElementState::Pressed,
                    true,
                ),
                KeyDispatchAction::ApprovePending
            );
            assert_eq!(
                resolve_key_action_with_physical_and_approval(
                    &Key::Unidentified(NativeKey::Unidentified),
                    Some(PhysicalKey::Code(KeyCode::NumpadEnter)),
                    None,
                    mods,
                    ElementState::Pressed,
                    false,
                ),
                KeyDispatchAction::None
            );
        }
    }

    #[test]
    fn digits_numpad_special_keys_option_composed_cjk_punctuation_and_ime_commit_dispatch_cleanly()
    {
        use winit::keyboard::{KeyCode, NativeKey, PhysicalKey};

        let none = ModifiersState::empty();
        let shift = ModifiersState::SHIFT;
        let alt = ModifiersState::ALT;
        let cmd = ModifiersState::SUPER;
        let ctrl = ModifiersState::CONTROL;

        // 1. All top-row digits 0-9 + numpad digits Numpad0..Numpad9
        let top_digits = [
            (KeyCode::Digit0, "0"),
            (KeyCode::Digit1, "1"),
            (KeyCode::Digit2, "2"),
            (KeyCode::Digit3, "3"),
            (KeyCode::Digit4, "4"),
            (KeyCode::Digit5, "5"),
            (KeyCode::Digit6, "6"),
            (KeyCode::Digit7, "7"),
            (KeyCode::Digit8, "8"),
            (KeyCode::Digit9, "9"),
        ];
        let numpad_digits = [
            (KeyCode::Numpad0, "0"),
            (KeyCode::Numpad1, "1"),
            (KeyCode::Numpad2, "2"),
            (KeyCode::Numpad3, "3"),
            (KeyCode::Numpad4, "4"),
            (KeyCode::Numpad5, "5"),
            (KeyCode::Numpad6, "6"),
            (KeyCode::Numpad7, "7"),
            (KeyCode::Numpad8, "8"),
            (KeyCode::Numpad9, "9"),
        ];
        for (code, digit) in top_digits.into_iter().chain(numpad_digits) {
            assert_eq!(
                resolve_key_action_with_physical(
                    &Key::Character(digit.into()),
                    Some(PhysicalKey::Code(code)),
                    Some(digit),
                    none,
                    ElementState::Pressed,
                ),
                KeyDispatchAction::SendText(digit.to_string())
            );
            // Physical fallback when logical key is unidentified and text is None
            assert_eq!(
                resolve_key_action_with_physical(
                    &Key::Unidentified(NativeKey::Unidentified),
                    Some(PhysicalKey::Code(code)),
                    None,
                    none,
                    ElementState::Pressed,
                ),
                KeyDispatchAction::SendText(digit.to_string())
            );
        }

        // 2. Special editing / navigation keys + NumpadEnter
        let special = [
            (
                Key::Named(NamedKey::Backspace),
                KeyCode::Backspace,
                Some("\x08"),
                "Backspace",
            ),
            (
                Key::Named(NamedKey::Delete),
                KeyCode::Delete,
                Some("\x7f"),
                "Delete",
            ),
            (
                Key::Named(NamedKey::Enter),
                KeyCode::Enter,
                Some("\r"),
                "Enter",
            ),
            (
                Key::Named(NamedKey::Enter),
                KeyCode::NumpadEnter,
                Some("\r"),
                "Enter",
            ),
            (Key::Named(NamedKey::Tab), KeyCode::Tab, Some("\t"), "Tab"),
            (
                Key::Named(NamedKey::Escape),
                KeyCode::Escape,
                Some("\x1b"),
                "Back",
            ),
            (
                Key::Named(NamedKey::ArrowUp),
                KeyCode::ArrowUp,
                None,
                "ArrowUp",
            ),
            (
                Key::Named(NamedKey::ArrowDown),
                KeyCode::ArrowDown,
                None,
                "ArrowDown",
            ),
            (
                Key::Named(NamedKey::ArrowLeft),
                KeyCode::ArrowLeft,
                None,
                "ArrowLeft",
            ),
            (
                Key::Named(NamedKey::ArrowRight),
                KeyCode::ArrowRight,
                None,
                "ArrowRight",
            ),
        ];
        for (logical, code, text, expected_key) in special {
            assert_eq!(
                resolve_key_action_with_physical(
                    &logical,
                    Some(PhysicalKey::Code(code)),
                    text,
                    none,
                    ElementState::Pressed,
                ),
                KeyDispatchAction::SendKey(expected_key)
            );
        }
        // NumpadEnter with unidentified logical key still maps to Enter
        assert_eq!(
            resolve_key_action_with_physical(
                &Key::Unidentified(NativeKey::Unidentified),
                Some(PhysicalKey::Code(KeyCode::NumpadEnter)),
                Some("\r"),
                none,
                ElementState::Pressed,
            ),
            KeyDispatchAction::SendKey("Enter")
        );

        // 3. Option/Alt-composed printable characters allowed when !super && !ctrl
        for (ch, mods) in [("#", alt), ("å", alt), ("™", alt), ("€", alt | shift)] {
            assert_eq!(
                resolve_key_action_with_physical(
                    &Key::Character(ch.into()),
                    None,
                    Some(ch),
                    mods,
                    ElementState::Pressed,
                ),
                KeyDispatchAction::SendText(ch.to_string())
            );
        }
        // Alt + non-ASCII composed character without `text` still works; Cmd/Ctrl+Alt stays blocked
        assert_eq!(
            resolve_key_action_with_physical(
                &Key::Character("é".into()),
                None,
                None,
                alt,
                ElementState::Pressed,
            ),
            KeyDispatchAction::SendText("é".to_string())
        );
        assert_eq!(
            resolve_key_action_with_physical(
                &Key::Character("é".into()),
                None,
                Some("é"),
                cmd | alt,
                ElementState::Pressed,
            ),
            KeyDispatchAction::None
        );
        assert_eq!(
            resolve_key_action_with_physical(
                &Key::Character("é".into()),
                None,
                Some("é"),
                ctrl | alt,
                ElementState::Pressed,
            ),
            KeyDispatchAction::None
        );
        // Alt+Tab must NOT forward Tab to phone
        assert_eq!(
            resolve_key_action_with_physical(
                &Key::Named(NamedKey::Tab),
                Some(PhysicalKey::Code(KeyCode::Tab)),
                None,
                alt,
                ElementState::Pressed,
            ),
            KeyDispatchAction::None
        );

        // 4. Direct macOS Chinese full-width punctuation (`hasMarkedText == false` -> KeyboardInput)
        for punct in ["，", "。", "！", "？", "：", "；", "（", "）"] {
            assert_eq!(
                resolve_key_action_with_physical(
                    &Key::Character(punct.into()),
                    Some(PhysicalKey::Code(KeyCode::Comma)),
                    Some(punct),
                    none,
                    ElementState::Pressed,
                ),
                KeyDispatchAction::SendText(punct.to_string())
            );
        }

        // 5. `Ime::Commit("你好微信")` sanitizes cleanly and dispatches exact WsClientMessage::Text
        let wakes = Arc::new(AtomicUsize::new(0));
        let wakes_cb = Arc::clone(&wakes);
        let client = DaemonClientHandle::new_for_test(Arc::new(move || {
            wakes_cb.fetch_add(1, Ordering::SeqCst);
        }));
        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
        let dev_id = "ios:iphone-ime";
        {
            let mut store = client.store.lock().unwrap();
            store.insert_test_tile(make_tile_snapshot(dev_id, None).descriptor, Some(tx));
        }

        let committed = sanitize_ime_commit_text("你好微信").expect("valid CJK commit");
        assert!(dispatch_text_or_record_error(
            &client,
            dev_id,
            committed,
            "Device mirror stream is not ready for text input",
        ));
        assert_eq!(
            rx.try_recv().ok(),
            Some(WsClientMessage::Text {
                text: "你好微信".to_string()
            })
        );
        assert!(dispatch_key_or_record_error(&client, dev_id, "SelectAll"));
        assert_eq!(
            rx.try_recv().ok(),
            Some(WsClientMessage::KeyPress {
                key: "SelectAll".to_string()
            })
        );
        assert!(
            client
                .snapshot_for(dev_id, mgo_core::now_ms())
                .unwrap()
                .last_input_error
                .is_none(),
            "successful text/key dispatch must not record an error"
        );
    }

    #[test]
    fn send_text_key_and_clipboard_failures_surface_local_input_error_and_wake_ui() {
        let wakes = Arc::new(AtomicUsize::new(0));
        let wakes_cb = Arc::clone(&wakes);
        let client = DaemonClientHandle::new_for_test(Arc::new(move || {
            wakes_cb.fetch_add(1, Ordering::SeqCst);
        }));

        // Disconnected device (`input_tx: None`)
        let dev_id = "android:disconnected-1";
        {
            let mut store = client.store.lock().unwrap();
            store.insert_test_tile(make_tile_snapshot(dev_id, None).descriptor, None);
        }

        // 1. `send_text` failure surfaces `STREAM_DISCONNECTED` + wakes UI (never silent drop!)
        assert!(!dispatch_text_or_record_error(
            &client,
            dev_id,
            "你好微信".to_string(),
            "Device mirror stream is not ready for text input",
        ));
        let err = client
            .snapshot_for(dev_id, mgo_core::now_ms())
            .unwrap()
            .last_input_error
            .expect("send_text failure must record local input error");
        assert_eq!(err.code, "STREAM_DISCONNECTED");
        assert_eq!(wakes.load(Ordering::SeqCst), 1);

        // 2. `send_input` key press failure surfaces `STREAM_DISCONNECTED` + wakes UI
        assert!(!dispatch_key_or_record_error(&client, dev_id, "Copy"));
        let err = client
            .snapshot_for(dev_id, mgo_core::now_ms())
            .unwrap()
            .last_input_error
            .expect("key press failure must record local input error");
        assert_eq!(err.code, "STREAM_DISCONNECTED");
        assert!(err.message.contains("key input"));
        assert!(wakes.load(Ordering::SeqCst) >= 2);

        // 3. Clipboard paste errors surface distinct concise local error notices
        for (clip_err, expected_code) in [
            (ClipboardReadError::EmptyOrNonText, "CLIPBOARD_EMPTY"),
            (ClipboardReadError::Timeout, "CLIPBOARD_TIMEOUT"),
            (ClipboardReadError::Unavailable, "CLIPBOARD_UNAVAILABLE"),
        ] {
            let before = wakes.load(Ordering::SeqCst);
            assert!(!dispatch_clipboard_paste_result(
                &client,
                dev_id,
                Err(clip_err)
            ));
            let err = client
                .snapshot_for(dev_id, mgo_core::now_ms())
                .unwrap()
                .last_input_error
                .expect("clipboard failure must record local input error");
            assert_eq!(err.code, expected_code);
            assert!(!err.message.is_empty());
            assert!(
                wakes.load(Ordering::SeqCst) > before,
                "async clipboard error {expected_code} must wake the UI event loop"
            );
        }

        // 4. Valid clipboard text on disconnected stream surfaces `STREAM_DISCONNECTED`
        let before = wakes.load(Ordering::SeqCst);
        assert!(!dispatch_clipboard_paste_result(
            &client,
            dev_id,
            Ok("paste payload".to_string()),
        ));
        let err = client
            .snapshot_for(dev_id, mgo_core::now_ms())
            .unwrap()
            .last_input_error
            .expect("disconnected paste must record STREAM_DISCONNECTED");
        assert_eq!(err.code, "STREAM_DISCONNECTED");
        assert!(wakes.load(Ordering::SeqCst) > before);
    }

    #[test]
    fn ime_cursor_area_anchors_to_lower_center_and_updates_to_last_clicked_screen_point() {
        let (_, _, wl) = single_phone_layout("ios:ime-anchor", 1170, 2532);
        let tile = wl.tile.as_ref().expect("phone tile");
        let r = tile.screen_rect;

        // 1. Default (spawn/resize before first click): lower-center of screen_rect, never (0, 0).
        let (x0, y0, w0, h0) = compute_ime_cursor_area(&wl, None);
        assert!(x0 > r.x as f64 && x0 + w0 <= (r.x + r.w) as f64 + 0.01);
        assert!(y0 > (r.y + r.h * 0.65) as f64 && y0 + h0 <= (r.y + r.h) as f64 + 0.01);
        assert!(w0 > 0.0 && h0 > 0.0);

        // 2. User clicks inside chat input box near bottom of phone screen: anchor tracks click!
        let click_x = r.x + r.w * 0.30;
        let click_y = r.y + r.h * 0.88;
        let (x1, y1, w1, h1) = compute_ime_cursor_area(&wl, Some((click_x, click_y)));
        assert!(((x1 + w1 * 0.5) - click_x as f64).abs() <= 1.0);
        assert!(((y1 + h1 * 0.5) - click_y as f64).abs() <= 1.0);

        // 3. Click near top-left corner of screen_rect clamps cleanly inside screen_rect.
        let (x2, y2, w2, h2) = compute_ime_cursor_area(&wl, Some((r.x + 1.0, r.y + 1.0)));
        assert!((x2 - r.x as f64).abs() <= 0.01);
        assert!((y2 - r.y as f64).abs() <= 0.01);
        assert!(x2 + w2 <= (r.x + r.w) as f64 + 0.01);
        assert!(y2 + h2 <= (r.y + r.h) as f64 + 0.01);

        // 4. Stale click outside screen_rect falls back safely to lower-center.
        let (x3, y3, w3, h3) = compute_ime_cursor_area(&wl, Some((0.0, 0.0)));
        assert!((x3 - x0).abs() <= 0.01);
        assert!((y3 - y0).abs() <= 0.01);
        assert!((w3 - w0).abs() <= 0.01);
        assert!((h3 - h0).abs() <= 0.01);
    }
}
