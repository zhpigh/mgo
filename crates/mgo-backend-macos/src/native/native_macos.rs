//! Real macOS dependencies for the native desktop input port.
//!
//! This module is compiled only on `target_os = "macos"`. It declares the
//! public C APIs it needs directly against the system frameworks, so the crate
//! keeps zero third-party dependencies and still compiles on Linux, where this
//! module does not exist.
//!
//! Safety and privacy rules enforced here:
//!
//! * permission probing is read-only. It calls `AXIsProcessTrusted`,
//!   `IOHIDCheckAccess` and `CGPreflightScreenCaptureAccess`; it never calls
//!   the option-bearing prompting variants, `CGRequestScreenCaptureAccess`,
//!   `tccutil`, or anything that writes the TCC database;
//! * display geometry comes from the live display list (`CGMainDisplayID` /
//!   `CGDisplayBounds` / `CGDisplayPixelsWide/High`), never a constant;
//! * events are posted with `CGEventPost` (system-wide, the desktop-control
//!   product path) or, for a scratch-surface behaviour probe,
//!   `CGEventPostToPid` so the effect is confined to a process we own.

use std::{
    ffi::c_void,
    os::raw::c_int,
    sync::{Arc, Mutex, MutexGuard},
    thread,
    time::Duration,
};

use crate::{
    capability::{MacOsPermission, PermissionState},
    native::{
        DisplayGeometry, DisplayPoint, DisplayProvider, EventInjector, PermissionProber, VirtualKey,
    },
    port::MacOsBackendError,
};

#[repr(C)]
#[derive(Clone, Copy)]
struct CGPoint {
    x: f64,
    y: f64,
}

#[repr(C)]
#[derive(Clone, Copy)]
struct CGSize {
    width: f64,
    height: f64,
}

#[repr(C)]
#[derive(Clone, Copy)]
struct CGRect {
    origin: CGPoint,
    size: CGSize,
}

type CGEventRef = *mut c_void;
type CGEventSourceRef = *mut c_void;

// CoreGraphics event types.
const K_CG_HID_EVENT_TAP: u32 = 0;
const K_CG_EVENT_LEFT_MOUSE_DOWN: u32 = 1;
const K_CG_EVENT_LEFT_MOUSE_UP: u32 = 2;
const K_CG_EVENT_LEFT_MOUSE_DRAGGED: u32 = 6;
const K_CG_MOUSE_BUTTON_LEFT: u32 = 0;
const K_CG_EVENT_SOURCE_STATE_HID_SYSTEM: i32 = 1;
// IOKit Input Monitoring request type.
const K_IO_HID_REQUEST_TYPE_LISTEN_EVENT: u32 = 1;

#[link(name = "ApplicationServices", kind = "framework")]
unsafe extern "C" {
    fn AXIsProcessTrusted() -> u8;
    fn CGPreflightScreenCaptureAccess() -> u8;
    fn CGMainDisplayID() -> u32;
    fn CGDisplayBounds(display: u32) -> CGRect;
    fn CGDisplayPixelsWide(display: u32) -> usize;
    fn CGDisplayPixelsHigh(display: u32) -> usize;
    fn CGDisplayIsActive(display: u32) -> u32;
    fn CGDisplayIsOnline(display: u32) -> u32;
    fn CGDisplayIsAsleep(display: u32) -> u32;
    fn CGEventSourceCreate(state: i32) -> CGEventSourceRef;
    fn CGEventCreateMouseEvent(
        source: CGEventSourceRef,
        mouse_type: u32,
        mouse_cursor_position: CGPoint,
        mouse_button: u32,
    ) -> CGEventRef;
    fn CGEventCreateKeyboardEvent(
        source: CGEventSourceRef,
        virtual_key: u16,
        key_down: bool,
    ) -> CGEventRef;
    fn CGEventKeyboardSetUnicodeString(
        event: CGEventRef,
        string_length: usize,
        unicode_string: *const u16,
    );
    fn CGEventPost(tap: u32, event: CGEventRef);
    fn CGEventPostToPid(pid: c_int, event: CGEventRef);
}

#[link(name = "IOKit", kind = "framework")]
unsafe extern "C" {
    fn IOHIDCheckAccess(request_type: u32) -> i32;
}

#[link(name = "CoreFoundation", kind = "framework")]
unsafe extern "C" {
    fn CFRelease(cf: *mut c_void);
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
        Arc::new(MacOsEventInjector::system()),
    )
}

/// Read-only TCC probing through the public preflight APIs.
pub(crate) struct SystemPermissionProber;

impl PermissionProber for SystemPermissionProber {
    fn permission_state(&self, permission: MacOsPermission) -> PermissionState {
        match permission {
            MacOsPermission::Accessibility => {
                // `AXIsProcessTrusted` is the non-prompting variant. It does
                // not distinguish "never asked" from "refused", and the
                // public API cannot, so a false result is `NotDetermined`.
                // Reading `TCC.db` would be a bypass and is never done.
                if unsafe { AXIsProcessTrusted() } != 0 {
                    PermissionState::Granted
                } else {
                    PermissionState::NotDetermined
                }
            }
            MacOsPermission::InputMonitoring => {
                // 0 granted, 1 denied, 2 unknown. This call does not prompt.
                match unsafe { IOHIDCheckAccess(K_IO_HID_REQUEST_TYPE_LISTEN_EVENT) } {
                    0 => PermissionState::Granted,
                    1 => PermissionState::Denied,
                    _ => PermissionState::NotDetermined,
                }
            }
            MacOsPermission::ScreenRecording => {
                // `CGPreflightScreenCaptureAccess` is the preflight variant.
                // It returns false both for "refused" and for "not yet
                // granted", so false maps to `NotDetermined`; the prompting
                // `CGRequestScreenCaptureAccess` is never called.
                if unsafe { CGPreflightScreenCaptureAccess() } != 0 {
                    PermissionState::Granted
                } else {
                    PermissionState::NotDetermined
                }
            }
        }
    }
}

/// Live geometry of the main display.
pub(crate) struct SystemDisplayProvider;

impl DisplayProvider for SystemDisplayProvider {
    fn main_display(&self) -> Result<DisplayGeometry, MacOsBackendError> {
        // SAFETY: every call below is a read-only CoreGraphics query with a
        // display id that came from `CGMainDisplayID`.
        unsafe {
            let display_id = CGMainDisplayID();
            if display_id == 0 {
                return Err(MacOsBackendError::NotConnected);
            }
            if CGDisplayIsOnline(display_id) == 0
                || CGDisplayIsActive(display_id) == 0
                || CGDisplayIsAsleep(display_id) != 0
            {
                return Err(MacOsBackendError::NotConnected);
            }
            let bounds = CGDisplayBounds(display_id);
            let width_points = bounds.size.width;
            let height_points = bounds.size.height;
            if !width_points.is_finite()
                || !height_points.is_finite()
                || width_points <= 0.0
                || height_points <= 0.0
            {
                return Err(MacOsBackendError::NotConnected);
            }
            let pixel_width = CGDisplayPixelsWide(display_id);
            let pixel_height = CGDisplayPixelsHigh(display_id);
            if pixel_width == 0 || pixel_height == 0 {
                return Err(MacOsBackendError::NotConnected);
            }
            let pixel_width =
                u32::try_from(pixel_width).map_err(|_| MacOsBackendError::Unsupported)?;
            let pixel_height =
                u32::try_from(pixel_height).map_err(|_| MacOsBackendError::Unsupported)?;
            let scale = f64::from(pixel_width) / width_points;
            if !scale.is_finite() || scale <= 0.0 {
                return Err(MacOsBackendError::Unsupported);
            }
            Ok(DisplayGeometry {
                display_id,
                origin_x: bounds.origin.x,
                origin_y: bounds.origin.y,
                width_points,
                height_points,
                pixel_width,
                pixel_height,
                scale,
            })
        }
    }
}

/// Where a posted event is delivered.
#[derive(Debug, Clone, Copy)]
enum EventTarget {
    /// The system-wide HID event stream. This is the desktop-control path: the
    /// event goes to whatever application currently owns focus.
    System,
    /// A single process, used by the scratch-surface behaviour probe so the
    /// probe cannot affect any other application.
    #[allow(dead_code)]
    Process(c_int),
}

/// Owned CoreFoundation object with a release-on-drop guard.
struct OwnedObject(*mut c_void);

impl OwnedObject {
    fn from_raw(raw: *mut c_void) -> Result<Self, MacOsBackendError> {
        if raw.is_null() {
            // Nothing was created, but the caller is already on the dispatch
            // path; report the ambiguous outcome rather than a false
            // no-effect claim.
            Err(MacOsBackendError::TransportFailure)
        } else {
            Ok(Self(raw))
        }
    }

    const fn as_ptr(&self) -> *mut c_void {
        self.0
    }
}

impl Drop for OwnedObject {
    fn drop(&mut self) {
        if !self.0.is_null() {
            // SAFETY: the pointer came from a CoreFoundation create function
            // with a +1 retain count and is released exactly once here.
            unsafe { CFRelease(self.0) };
        }
    }
}

/// A created event source, or a null source (CoreGraphics accepts null and
/// uses the default source).
struct EventSource(CGEventSourceRef);

impl EventSource {
    fn create() -> Self {
        // SAFETY: read-only factory call.
        Self(unsafe { CGEventSourceCreate(K_CG_EVENT_SOURCE_STATE_HID_SYSTEM) })
    }

    const fn as_ptr(&self) -> CGEventSourceRef {
        self.0
    }
}

impl Drop for EventSource {
    fn drop(&mut self) {
        if !self.0.is_null() {
            // SAFETY: created above with a +1 retain count.
            unsafe { CFRelease(self.0) };
        }
    }
}

#[derive(Debug, Default, Clone, Copy)]
struct HeldInput {
    mouse: Option<DisplayPoint>,
    keycode: Option<u16>,
}

/// Real event injector built on the public CoreGraphics event APIs.
pub(crate) struct MacOsEventInjector {
    target: EventTarget,
    held: Mutex<HeldInput>,
}

impl MacOsEventInjector {
    /// The production injector: system-wide dispatch to the focused app.
    pub(crate) fn system() -> Self {
        Self {
            target: EventTarget::System,
            held: Mutex::new(HeldInput::default()),
        }
    }

    /// An injector confined to one process.
    ///
    /// Used only by the opt-in scratch-surface behaviour probe, so a real
    /// injection can be observed without touching any other application.
    #[cfg(test)]
    pub(crate) fn for_process(pid: c_int) -> Self {
        Self {
            target: EventTarget::Process(pid),
            held: Mutex::new(HeldInput::default()),
        }
    }

    fn held(&self) -> MutexGuard<'_, HeldInput> {
        self.held
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    fn post(&self, event: &OwnedObject) {
        // SAFETY: `event` is a live CoreGraphics event owned by the guard.
        unsafe {
            match self.target {
                EventTarget::System => CGEventPost(K_CG_HID_EVENT_TAP, event.as_ptr()),
                EventTarget::Process(pid) => CGEventPostToPid(pid, event.as_ptr()),
            }
        }
    }

    fn mouse_event(
        source: CGEventSourceRef,
        event_type: u32,
        point: DisplayPoint,
    ) -> Result<OwnedObject, MacOsBackendError> {
        let position = CGPoint {
            x: point.x,
            y: point.y,
        };
        // SAFETY: read-only factory call; the returned event is owned by the
        // guard and released by `OwnedObject::drop`.
        let raw = unsafe {
            CGEventCreateMouseEvent(source, event_type, position, K_CG_MOUSE_BUTTON_LEFT)
        };
        OwnedObject::from_raw(raw)
    }

    fn key_event(
        source: CGEventSourceRef,
        keycode: u16,
        key_down: bool,
    ) -> Result<OwnedObject, MacOsBackendError> {
        // SAFETY: read-only factory call.
        let raw = unsafe { CGEventCreateKeyboardEvent(source, keycode, key_down) };
        OwnedObject::from_raw(raw)
    }

    fn set_unicode(event: &OwnedObject, units: &[u16]) {
        // SAFETY: `event` is live and `units` outlives the call.
        unsafe {
            CGEventKeyboardSetUnicodeString(event.as_ptr(), units.len(), units.as_ptr());
        }
    }

    fn hold_mouse(&self, point: DisplayPoint) {
        self.held().mouse = Some(point);
    }

    fn hold_key(&self, keycode: u16) {
        self.held().keycode = Some(keycode);
    }
}

/// A short pause between the down/drag/up events of one gesture.
///
/// CoreGraphics queues posted events asynchronously; this small separation
/// keeps the ordering visible to the receiving application.
fn pause() {
    thread::sleep(Duration::from_millis(2));
}

impl EventInjector for MacOsEventInjector {
    fn tap(&self, point: DisplayPoint) -> Result<(), MacOsBackendError> {
        let source = EventSource::create();
        let down = Self::mouse_event(source.as_ptr(), K_CG_EVENT_LEFT_MOUSE_DOWN, point)?;
        self.post(&down);
        pause();
        let up = match Self::mouse_event(source.as_ptr(), K_CG_EVENT_LEFT_MOUSE_UP, point) {
            Ok(event) => event,
            Err(error) => {
                // The button is down and the release event could not be
                // created. Record it so `release_held` can still confirm a
                // later release.
                self.hold_mouse(point);
                return Err(error);
            }
        };
        self.post(&up);
        Ok(())
    }

    fn swipe(&self, from: DisplayPoint, to: DisplayPoint) -> Result<(), MacOsBackendError> {
        const STEPS: u32 = 8;
        let source = EventSource::create();
        let down = Self::mouse_event(source.as_ptr(), K_CG_EVENT_LEFT_MOUSE_DOWN, from)?;
        self.post(&down);
        pause();
        let mut last = from;
        for step in 1..=STEPS {
            let progress = f64::from(step) / f64::from(STEPS);
            let point = DisplayPoint {
                x: from.x + (to.x - from.x) * progress,
                y: from.y + (to.y - from.y) * progress,
            };
            let dragged =
                match Self::mouse_event(source.as_ptr(), K_CG_EVENT_LEFT_MOUSE_DRAGGED, point) {
                    Ok(event) => event,
                    Err(error) => {
                        self.hold_mouse(last);
                        return Err(error);
                    }
                };
            self.post(&dragged);
            last = point;
            pause();
        }
        let up = match Self::mouse_event(source.as_ptr(), K_CG_EVENT_LEFT_MOUSE_UP, to) {
            Ok(event) => event,
            Err(error) => {
                self.hold_mouse(last);
                return Err(error);
            }
        };
        self.post(&up);
        Ok(())
    }

    fn text(&self, text: &str) -> Result<(), MacOsBackendError> {
        let units: Vec<u16> = text.encode_utf16().collect();
        let source = EventSource::create();
        let down = Self::key_event(source.as_ptr(), 0, true)?;
        Self::set_unicode(&down, &units);
        self.post(&down);
        pause();
        let up = Self::key_event(source.as_ptr(), 0, false)?;
        Self::set_unicode(&up, &units);
        self.post(&up);
        Ok(())
    }

    fn key(&self, key: VirtualKey) -> Result<(), MacOsBackendError> {
        let source = EventSource::create();
        let down = Self::key_event(source.as_ptr(), key.keycode, true)?;
        self.post(&down);
        pause();
        let up = match Self::key_event(source.as_ptr(), key.keycode, false) {
            Ok(event) => event,
            Err(error) => {
                self.hold_key(key.keycode);
                return Err(error);
            }
        };
        self.post(&up);
        Ok(())
    }

    fn release_held(&self) -> Result<(), MacOsBackendError> {
        let (mouse, keycode) = {
            let held = self.held();
            (held.mouse, held.keycode)
        };
        let source = EventSource::create();
        if let Some(point) = mouse {
            let up = Self::mouse_event(source.as_ptr(), K_CG_EVENT_LEFT_MOUSE_UP, point)?;
            self.post(&up);
            self.held().mouse = None;
        }
        if let Some(keycode) = keycode {
            let up = Self::key_event(source.as_ptr(), keycode, false)?;
            self.post(&up);
            self.held().keycode = None;
        }
        // Nothing held is a truthful confirmation: there is no input to
        // release and none was released.
        Ok(())
    }
}
