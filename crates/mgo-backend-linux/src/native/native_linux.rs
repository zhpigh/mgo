//! Real Linux dependencies for the native desktop input port.
//!
//! This module is compiled only on `target_os = "linux"`. It loads the public
//! Xlib and XTest entry points at runtime with `dlopen` / `dlsym`, so the
//! crate keeps zero third-party dependencies and links on a host that has no
//! X11 development package installed. When the libraries are absent, the
//! input API family is genuinely absent and the backend reports `Unsupported`.
//!
//! Safety and privacy rules enforced here:
//!
//! * the permission probe is read-only. It opens an X11 display to read the
//!   authorization and XTest extension state and closes it again; it never
//!   grabs the server, changes the keyboard map outside a text gesture, or
//!   injects anything;
//! * geometry comes from the live default screen (`XDisplayWidth` /
//!   `XDisplayHeight`), never a constant;
//! * input is injected with XTest, the sanctioned X11 input mechanism;
//! * a Wayland session is refused before an X11 connection is even opened,
//!   because XTest through XWayland cannot drive native Wayland clients and
//!   this backend never routes input through a mirror window.
//!
//! The text path follows the public X11 convention for arbitrary Unicode: it
//! temporarily maps one unused keycode to the character's keysym, presses it,
//! and restores the original mapping. That is a transient change to the
//! keyboard map owned by this process's connection, not a permission bypass.

use std::{
    ffi::{c_char, c_int, c_uint, c_ulong, c_void},
    ptr,
    sync::{Arc, Mutex, MutexGuard, OnceLock},
};

use crate::{
    capability::{LinuxPermission, PermissionState},
    native::{
        DisplayGeometry, DisplayPoint, DisplayProvider, EventInjector, PermissionProber, VirtualKey,
    },
    port::LinuxBackendError,
};

type XDisplay = c_void;
type XKeySym = c_ulong;
type XKeyCode = u8;

const RTLD_NOW: c_int = 2;
const RTLD_LOCAL: c_int = 0;

// The number of intermediate moves in one swipe.
const SWIPE_STEPS: u32 = 8;

unsafe extern "C" {
    fn dlopen(filename: *const c_char, flags: c_int) -> *mut c_void;
    fn dlsym(handle: *mut c_void, symbol: *const c_char) -> *mut c_void;
}

type XOpenDisplayFn = unsafe extern "C" fn(*const c_char) -> *mut XDisplay;
type XCloseDisplayFn = unsafe extern "C" fn(*mut XDisplay) -> c_int;
type XDefaultScreenFn = unsafe extern "C" fn(*mut XDisplay) -> c_int;
type XDisplayWidthFn = unsafe extern "C" fn(*mut XDisplay, c_int) -> c_int;
type XDisplayHeightFn = unsafe extern "C" fn(*mut XDisplay, c_int) -> c_int;
type XFlushFn = unsafe extern "C" fn(*mut XDisplay) -> c_int;
type XSyncFn = unsafe extern "C" fn(*mut XDisplay, c_int) -> c_int;
type XKeysymToKeycodeFn = unsafe extern "C" fn(*mut XDisplay, XKeySym) -> XKeyCode;
type XDisplayKeycodesFn = unsafe extern "C" fn(*mut XDisplay, *mut c_int, *mut c_int) -> c_int;
type XGetKeyboardMappingFn =
    unsafe extern "C" fn(*mut XDisplay, XKeyCode, c_int, *mut c_int) -> *mut XKeySym;
type XChangeKeyboardMappingFn =
    unsafe extern "C" fn(*mut XDisplay, c_int, c_int, *const XKeySym, c_int) -> c_int;
type XFreeFn = unsafe extern "C" fn(*mut c_void) -> c_int;
type XTestFakeMotionEventFn =
    unsafe extern "C" fn(*mut XDisplay, c_int, c_int, c_int, c_ulong) -> c_int;
type XTestFakeButtonEventFn = unsafe extern "C" fn(*mut XDisplay, c_uint, c_int, c_ulong) -> c_int;
type XTestFakeKeyEventFn = unsafe extern "C" fn(*mut XDisplay, c_uint, c_int, c_ulong) -> c_int;
type XTestQueryExtensionFn =
    unsafe extern "C" fn(*mut XDisplay, *mut c_int, *mut c_int, *mut c_int, *mut c_int) -> c_int;

/// The loaded Xlib / XTest entry points.
///
/// The libraries are never `dlclose`d, so the handles do not need to be kept.
/// Every entry point is immutable after loading, which is what makes sharing
/// the table across threads sound. Each `XDisplay` connection is opened and
/// closed on one thread at a time and is never shared.
struct X11Api {
    open_display: XOpenDisplayFn,
    close_display: XCloseDisplayFn,
    default_screen: XDefaultScreenFn,
    display_width: XDisplayWidthFn,
    display_height: XDisplayHeightFn,
    flush: XFlushFn,
    sync: XSyncFn,
    keysym_to_keycode: XKeysymToKeycodeFn,
    display_keycodes: XDisplayKeycodesFn,
    get_keyboard_mapping: XGetKeyboardMappingFn,
    change_keyboard_mapping: XChangeKeyboardMappingFn,
    free: XFreeFn,
    test_fake_motion_event: XTestFakeMotionEventFn,
    test_fake_button_event: XTestFakeButtonEventFn,
    test_fake_key_event: XTestFakeKeyEventFn,
    test_query_extension: XTestQueryExtensionFn,
}

// SAFETY: the table only holds immutable function pointers into libraries that
// are loaded for the process lifetime. It contains no mutable state.
unsafe impl Send for X11Api {}
// SAFETY: see the `Send` implementation above.
unsafe impl Sync for X11Api {}

fn open_library(names: &[&[u8]]) -> Option<*mut c_void> {
    for name in names {
        // SAFETY: `name` is a NUL-terminated byte string and `dlopen` only
        // reads it.
        let handle = unsafe { dlopen(name.as_ptr().cast(), RTLD_NOW | RTLD_LOCAL) };
        if !handle.is_null() {
            return Some(handle);
        }
    }
    None
}

/// Resolve one symbol to a function pointer.
///
/// # Safety
///
/// The caller must name a symbol whose real signature is `T`. Every use below
/// pairs a fixed name with its documented Xlib/XTest signature.
unsafe fn symbol<T: Copy>(handle: *mut c_void, name: &[u8]) -> Option<T> {
    // SAFETY: `handle` is a live library handle and `name` is NUL-terminated.
    let pointer = unsafe { dlsym(handle, name.as_ptr().cast()) };
    if pointer.is_null() {
        None
    } else {
        // SAFETY: the caller guarantees the signature; a function pointer and
        // a data pointer have the same size on every supported Linux target.
        Some(unsafe { std::mem::transmute_copy(&pointer) })
    }
}

fn load_api() -> Option<X11Api> {
    let x11 = open_library(&[b"libX11.so.6\0", b"libX11.so\0"])?;
    let xtst = open_library(&[b"libXtst.so.6\0", b"libXtst.so\0"])?;
    // SAFETY: every name below is the documented Xlib or XTest entry point and
    // is paired with its exact signature.
    unsafe {
        Some(X11Api {
            open_display: symbol(x11, b"XOpenDisplay\0")?,
            close_display: symbol(x11, b"XCloseDisplay\0")?,
            default_screen: symbol(x11, b"XDefaultScreen\0")?,
            display_width: symbol(x11, b"XDisplayWidth\0")?,
            display_height: symbol(x11, b"XDisplayHeight\0")?,
            flush: symbol(x11, b"XFlush\0")?,
            sync: symbol(x11, b"XSync\0")?,
            keysym_to_keycode: symbol(x11, b"XKeysymToKeycode\0")?,
            display_keycodes: symbol(x11, b"XDisplayKeycodes\0")?,
            get_keyboard_mapping: symbol(x11, b"XGetKeyboardMapping\0")?,
            change_keyboard_mapping: symbol(x11, b"XChangeKeyboardMapping\0")?,
            free: symbol(x11, b"XFree\0")?,
            test_fake_motion_event: symbol(xtst, b"XTestFakeMotionEvent\0")?,
            test_fake_button_event: symbol(xtst, b"XTestFakeButtonEvent\0")?,
            test_fake_key_event: symbol(xtst, b"XTestFakeKeyEvent\0")?,
            test_query_extension: symbol(xtst, b"XTestQueryExtension\0")?,
        })
    }
}

fn api() -> Option<&'static X11Api> {
    static API: OnceLock<Option<X11Api>> = OnceLock::new();
    API.get_or_init(load_api).as_ref()
}

/// A Wayland compositor session has no general input-injection protocol.
fn on_wayland() -> bool {
    if std::env::var_os("WAYLAND_DISPLAY").is_some() {
        return true;
    }
    std::env::var("XDG_SESSION_TYPE").is_ok_and(|value| value.eq_ignore_ascii_case("wayland"))
}

/// One open X11 display connection.
struct Session<'a> {
    api: &'a X11Api,
    display: *mut XDisplay,
}

impl<'a> Session<'a> {
    fn open(api: &'a X11Api) -> Option<Self> {
        // SAFETY: a null display name asks Xlib to use `$DISPLAY`.
        let display = unsafe { (api.open_display)(ptr::null()) };
        if display.is_null() {
            None
        } else {
            Some(Self { api, display })
        }
    }

    fn screen(&self) -> c_int {
        // SAFETY: `display` is a live connection owned by this session.
        unsafe { (self.api.default_screen)(self.display) }
    }

    fn width(&self, screen: c_int) -> c_int {
        // SAFETY: `display` is live and `screen` came from it.
        unsafe { (self.api.display_width)(self.display, screen) }
    }

    fn height(&self, screen: c_int) -> c_int {
        // SAFETY: `display` is live and `screen` came from it.
        unsafe { (self.api.display_height)(self.display, screen) }
    }

    fn has_xtest(&self) -> bool {
        let mut event_base = 0;
        let mut error_base = 0;
        let mut major = 0;
        let mut minor = 0;
        // SAFETY: `display` is live and every out-pointer is a local.
        let present = unsafe {
            (self.api.test_query_extension)(
                self.display,
                &mut event_base,
                &mut error_base,
                &mut major,
                &mut minor,
            )
        };
        present != 0
    }

    fn flush(&self) {
        // SAFETY: `display` is live.
        unsafe {
            (self.api.flush)(self.display);
        }
    }

    fn sync(&self) {
        // SAFETY: `display` is live; discard is false.
        unsafe {
            (self.api.sync)(self.display, 0);
        }
    }

    fn motion(&self, screen: c_int, point: DisplayPoint) -> bool {
        // SAFETY: `display` is live; XTest validates the coordinates.
        unsafe { (self.api.test_fake_motion_event)(self.display, screen, point.x, point.y, 0) != 0 }
    }

    fn button(&self, down: bool) -> bool {
        // SAFETY: `display` is live; button 1 is the primary button.
        unsafe { (self.api.test_fake_button_event)(self.display, 1, button_state(down), 0) != 0 }
    }

    fn key(&self, keycode: XKeyCode, down: bool) -> bool {
        // SAFETY: `display` is live; `keycode` is a valid X keycode.
        unsafe {
            (self.api.test_fake_key_event)(self.display, u32::from(keycode), button_state(down), 0)
                != 0
        }
    }

    fn keycode_for(&self, keysym: XKeySym) -> Option<XKeyCode> {
        // SAFETY: `display` is live.
        let keycode = unsafe { (self.api.keysym_to_keycode)(self.display, keysym) };
        if keycode == 0 { None } else { Some(keycode) }
    }

    /// Pick a spare keycode and return it with its current mapping.
    ///
    /// The returned mapping has one entry per keysym level so it can be
    /// restored exactly after the text gesture.
    fn spare_keycode(&self) -> Option<(XKeyCode, Vec<XKeySym>)> {
        let mut min = 0;
        let mut max = 0;
        // SAFETY: `display` is live and both out-pointers are locals.
        let ok = unsafe { (self.api.display_keycodes)(self.display, &mut min, &mut max) };
        if ok == 0 || min < 8 || max < min {
            return None;
        }
        let first = u8::try_from(min).ok()?;
        let count = max - min + 1;
        let mut per_keycode = 0;
        // SAFETY: `display` is live and the out-pointer is a local.
        let mapping = unsafe {
            (self.api.get_keyboard_mapping)(self.display, first, count, &mut per_keycode)
        };
        if mapping.is_null() || per_keycode <= 0 {
            return None;
        }
        let per_keycode = per_keycode as usize;
        let total = (count as usize) * per_keycode;
        // SAFETY: Xlib returned `total` initialised keysyms.
        let keysyms = unsafe { std::slice::from_raw_parts(mapping, total) };
        // Prefer a keycode whose every level is unbound (NoSymbol == 0).
        let mut chosen = None;
        for index in 0..count as usize {
            let start = index * per_keycode;
            if keysyms[start..start + per_keycode]
                .iter()
                .all(|keysym| *keysym == 0)
            {
                chosen = Some((
                    first.wrapping_add(index as u8),
                    keysyms[start..start + per_keycode].to_vec(),
                ));
                break;
            }
        }
        // If every keycode is bound, take the highest one and restore it.
        let chosen = chosen.or_else(|| {
            let index = count as usize - 1;
            let start = index * per_keycode;
            Some((
                first.wrapping_add(index as u8),
                keysyms[start..start + per_keycode].to_vec(),
            ))
        });
        // SAFETY: `mapping` came from `XGetKeyboardMapping` and is freed once.
        unsafe {
            (self.api.free)(mapping.cast());
        }
        chosen
    }

    fn set_keycode_mapping(&self, keycode: XKeyCode, keysyms: &[XKeySym]) -> bool {
        if keysyms.is_empty() {
            return false;
        }
        // SAFETY: `display` is live, `keysyms` is a live slice of exactly
        // `keysyms.len()` levels for one keycode.
        unsafe {
            (self.api.change_keyboard_mapping)(
                self.display,
                c_int::from(keycode),
                keysyms.len() as c_int,
                keysyms.as_ptr(),
                1,
            ) != 0
        }
    }

    fn type_text(&self, text: &str) -> Result<(), LinuxBackendError> {
        let Some((keycode, original)) = self.spare_keycode() else {
            return Err(LinuxBackendError::TransportFailure);
        };
        let mut result = Ok(());
        for character in text.chars() {
            let mut mapping = vec![0; original.len()];
            mapping[0] = keysym_for(character);
            if !self.set_keycode_mapping(keycode, &mapping) {
                result = Err(LinuxBackendError::TransportFailure);
                break;
            }
            self.sync();
            if !self.key(keycode, true) || !self.key(keycode, false) {
                result = Err(LinuxBackendError::TransportFailure);
                break;
            }
            self.sync();
        }
        // Always restore the mapping, even after a failure.
        if !self.set_keycode_mapping(keycode, &original) {
            result = Err(LinuxBackendError::TransportFailure);
        }
        self.sync();
        result
    }
}

impl Drop for Session<'_> {
    fn drop(&mut self) {
        // SAFETY: `display` came from `XOpenDisplay` and is closed once here.
        unsafe {
            (self.api.close_display)(self.display);
        }
    }
}

/// Map one Unicode scalar to its X11 keysym.
fn keysym_for(character: char) -> XKeySym {
    match character {
        '\n' | '\r' => 0xFF0D,
        '\t' => 0xFF09,
        character => {
            let code = character as u32;
            if (0x20..=0x7E).contains(&code) || (0xA0..=0xFF).contains(&code) {
                XKeySym::from(code)
            } else {
                // The X11 convention for a Unicode keysym outside Latin-1.
                0x0100_0000 + XKeySym::from(code)
            }
        }
    }
}

/// Build the production dependency set.
pub(crate) fn system_dependencies() -> (
    Arc<dyn PermissionProber>,
    Arc<dyn DisplayProvider>,
    Arc<dyn EventInjector>,
) {
    (
        Arc::new(SystemPermissionProber),
        Arc::new(SystemDisplayProvider),
        Arc::new(LinuxEventInjector::default()),
    )
}

/// Read-only X11 gate probing.
pub(crate) struct SystemPermissionProber;

impl PermissionProber for SystemPermissionProber {
    fn permission_state(&self, permission: LinuxPermission) -> PermissionState {
        match permission {
            // Observation gates. This port is input only: it never requests a
            // portal session, opens a PipeWire stream or connects to AT-SPI,
            // so it does not guess their state.
            LinuxPermission::PortalSession
            | LinuxPermission::ScreenCapture
            | LinuxPermission::Accessibility => PermissionState::NotDetermined,
            LinuxPermission::X11Authorization => {
                if on_wayland() {
                    return PermissionState::Restricted;
                }
                match api() {
                    None => PermissionState::NotDetermined,
                    Some(api) => match Session::open(api) {
                        Some(_) => PermissionState::Granted,
                        None => PermissionState::Denied,
                    },
                }
            }
            LinuxPermission::X11InputInjection => {
                if on_wayland() {
                    // Wayland has no general input-injection protocol.
                    return PermissionState::Restricted;
                }
                match api() {
                    None => PermissionState::Restricted,
                    Some(api) => match Session::open(api) {
                        None => PermissionState::Denied,
                        Some(session) => {
                            if session.has_xtest() {
                                PermissionState::Granted
                            } else {
                                PermissionState::Restricted
                            }
                        }
                    },
                }
            }
        }
    }
}

/// Live geometry of the default X11 screen.
pub(crate) struct SystemDisplayProvider;

impl DisplayProvider for SystemDisplayProvider {
    fn desktop_geometry(&self) -> Result<DisplayGeometry, LinuxBackendError> {
        if on_wayland() {
            // Never route input through XWayland or a mirror window.
            return Err(LinuxBackendError::PlatformBlocked);
        }
        let api = api().ok_or(LinuxBackendError::Unsupported)?;
        let session = Session::open(api).ok_or(LinuxBackendError::NotConnected)?;
        let screen = session.screen();
        let width = session.width(screen);
        let height = session.height(screen);
        if width <= 0 || height <= 0 {
            return Err(LinuxBackendError::NotConnected);
        }
        Ok(DisplayGeometry {
            screen,
            width: width as u32,
            height: height as u32,
        })
    }
}

#[derive(Debug, Default, Clone, Copy)]
struct HeldInput {
    button: bool,
    key: Option<XKeyCode>,
}

/// Real event injector built on XTest.
pub(crate) struct LinuxEventInjector {
    held: Mutex<HeldInput>,
}

impl Default for LinuxEventInjector {
    fn default() -> Self {
        Self {
            held: Mutex::new(HeldInput::default()),
        }
    }
}

impl LinuxEventInjector {
    fn held(&self) -> MutexGuard<'_, HeldInput> {
        self.held
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    fn hold_button(&self) {
        self.held().button = true;
    }

    fn hold_key(&self, keycode: XKeyCode) {
        self.held().key = Some(keycode);
    }

    fn open() -> Result<(&'static X11Api, Session<'static>), LinuxBackendError> {
        let api = api().ok_or(LinuxBackendError::Unsupported)?;
        let session = Session::open(api).ok_or(LinuxBackendError::NotConnected)?;
        Ok((api, session))
    }
}

impl EventInjector for LinuxEventInjector {
    fn tap(&self, point: DisplayPoint) -> Result<(), LinuxBackendError> {
        let (_, session) = Self::open()?;
        let screen = session.screen();
        if !session.motion(screen, point) || !session.button(true) || !session.button(false) {
            self.hold_button();
            return Err(LinuxBackendError::TransportFailure);
        }
        session.flush();
        Ok(())
    }

    fn swipe(&self, from: DisplayPoint, to: DisplayPoint) -> Result<(), LinuxBackendError> {
        let (_, session) = Self::open()?;
        let screen = session.screen();
        if !session.motion(screen, from) || !session.button(true) {
            self.hold_button();
            return Err(LinuxBackendError::TransportFailure);
        }
        for step in 1..=SWIPE_STEPS {
            let progress = f64::from(step) / f64::from(SWIPE_STEPS);
            let point = DisplayPoint {
                x: interpolate(from.x, to.x, progress),
                y: interpolate(from.y, to.y, progress),
            };
            if !session.motion(screen, point) {
                self.hold_button();
                return Err(LinuxBackendError::TransportFailure);
            }
        }
        if !session.button(false) {
            self.hold_button();
            return Err(LinuxBackendError::TransportFailure);
        }
        session.flush();
        Ok(())
    }

    fn text(&self, text: &str) -> Result<(), LinuxBackendError> {
        let (_, session) = Self::open()?;
        let result = session.type_text(text);
        session.flush();
        result
    }

    fn key(&self, key: VirtualKey) -> Result<(), LinuxBackendError> {
        let (_, session) = Self::open()?;
        let Some(keycode) = session.keycode_for(key.keysym) else {
            return Err(LinuxBackendError::TransportFailure);
        };
        if !session.key(keycode, true) || !session.key(keycode, false) {
            self.hold_key(keycode);
            return Err(LinuxBackendError::TransportFailure);
        }
        session.flush();
        Ok(())
    }

    fn release_held(&self) -> Result<(), LinuxBackendError> {
        let (button, key) = {
            let held = self.held();
            (held.button, held.key)
        };
        if !button && key.is_none() {
            // Nothing held is a truthful confirmation: there is no input to
            // release and none was released.
            return Ok(());
        }
        let (_, session) = Self::open()?;
        if button && !session.button(false) {
            return Err(LinuxBackendError::TransportFailure);
        }
        if let Some(keycode) = key {
            if !session.key(keycode, false) {
                return Err(LinuxBackendError::TransportFailure);
            }
        }
        session.flush();
        let mut held = self.held();
        held.button = false;
        held.key = None;
        Ok(())
    }
}

fn interpolate(from: i32, to: i32, progress: f64) -> i32 {
    let value = f64::from(from) + (f64::from(to) - f64::from(from)) * progress;
    value.round() as i32
}

/// XTest's `Bool` argument is a C `int`.
fn button_state(down: bool) -> c_int {
    if down { 1 } else { 0 }
}
