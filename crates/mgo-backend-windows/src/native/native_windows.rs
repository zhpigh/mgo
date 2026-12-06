//! Real Windows dependencies for the native desktop input port.
//!
//! This module is compiled only on `target_os = "windows"`. It declares the
//! public `user32` / `kernel32` APIs it needs directly, so the crate keeps zero
//! third-party dependencies and still compiles on every other host, where this
//! module does not exist.
//!
//! Safety and privacy rules enforced here:
//!
//! * the permission probe is read-only. It reads the process window station,
//!   the current input desktop name and the process token integrity level. It
//!   never calls `SetThreadDesktop`, `SwitchDesktop`, `SetProcessMitigationPolicy`
//!   or any elevation API, and it never touches the secure desktop;
//! * desktop geometry comes from the live `GetSystemMetrics` virtual-screen
//!   metrics, never a constant;
//! * events are posted with `SendInput`, the public UI-input path. Nothing is
//!   injected when the input desktop is not the interactive `Default` desktop.

use std::{
    ffi::c_void,
    os::raw::c_int,
    mem::size_of,
    ptr,
    sync::{Arc, Mutex, MutexGuard},
};

use crate::{
    capability::{PermissionState, WindowsPermission},
    native::{
        DisplayGeometry, DisplayPoint, DisplayProvider, EventInjector, PermissionProber, VirtualKey,
    },
    port::WindowsBackendError,
};

// `GetSystemMetrics` indices for the virtual screen.
const SM_XVIRTUALSCREEN: c_int = 76;
const SM_YVIRTUALSCREEN: c_int = 77;
const SM_CXVIRTUALSCREEN: c_int = 78;
const SM_CYVIRTUALSCREEN: c_int = 79;

// `GetUserObjectInformationW` index for the object name.
const UOI_NAME: c_int = 2;
// `OpenInputDesktop` desired access: read the object name only.
const DESKTOP_READOBJECTS: u32 = 0x0001;

// `OpenProcessToken` desired access and the integrity-level information class.
const TOKEN_QUERY: u32 = 0x0008;
const TOKEN_INTEGRITY_LEVEL: u32 = 25;

// Mandatory integrity level RIDs.
const SECURITY_MANDATORY_LOW_RID: u32 = 0x1000;
const SECURITY_MANDATORY_MEDIUM_RID: u32 = 0x2000;

// `SendInput` event types and flags.
const INPUT_MOUSE: u32 = 0;
const INPUT_KEYBOARD: u32 = 1;
const MOUSEEVENTF_MOVE: u32 = 0x0001;
const MOUSEEVENTF_LEFTDOWN: u32 = 0x0002;
const MOUSEEVENTF_LEFTUP: u32 = 0x0004;
const MOUSEEVENTF_ABSOLUTE: u32 = 0x8000;
const MOUSEEVENTF_VIRTUALDESK: u32 = 0x4000;
const KEYEVENTF_EXTENDEDKEY: u32 = 0x0001;
const KEYEVENTF_KEYUP: u32 = 0x0002;
const KEYEVENTF_UNICODE: u32 = 0x0004;

// The number of intermediate moves in one drag.
const DRAG_STEPS: u32 = 8;

// The fields below are written here and read by the operating system through
// `SendInput`; Rust never reads them back, so the dead-code lint would
// otherwise flag every field.
#[allow(dead_code)]
#[repr(C)]
#[derive(Clone, Copy)]
struct MouseInput {
    dx: i32,
    dy: i32,
    mouse_data: u32,
    flags: u32,
    time: u32,
    extra_info: usize,
}

#[allow(dead_code)]
#[repr(C)]
#[derive(Clone, Copy)]
struct KeyboardInput {
    virtual_key: u16,
    scan_code: u16,
    flags: u32,
    time: u32,
    extra_info: usize,
}

#[allow(dead_code)]
#[repr(C)]
union InputData {
    mouse: MouseInput,
    keyboard: KeyboardInput,
}

#[allow(dead_code)]
#[repr(C)]
struct Input {
    kind: u32,
    data: InputData,
}

#[repr(C, align(8))]
struct TokenBuffer([u8; 256]);

#[link(name = "user32")]
unsafe extern "system" {
    fn GetSystemMetrics(index: c_int) -> c_int;
    fn GetProcessWindowStation() -> *mut c_void;
    fn GetThreadDesktop(thread_id: u32) -> *mut c_void;
    fn GetUserObjectInformationW(
        object: *mut c_void,
        index: c_int,
        info: *mut c_void,
        length: u32,
        needed: *mut u32,
    ) -> c_int;
    fn OpenInputDesktop(flags: u32, inherit: c_int, access: u32) -> *mut c_void;
    fn CloseDesktop(desktop: *mut c_void) -> c_int;
    fn SendInput(count: u32, inputs: *const Input, size: c_int) -> u32;
}

#[link(name = "kernel32")]
unsafe extern "system" {
    fn GetCurrentThreadId() -> u32;
    fn GetCurrentProcess() -> *mut c_void;
    fn OpenProcessToken(process: *mut c_void, access: u32, token: *mut *mut c_void) -> c_int;
    fn GetTokenInformation(
        token: *mut c_void,
        class: u32,
        info: *mut c_void,
        length: u32,
        needed: *mut u32,
    ) -> c_int;
    fn CloseHandle(handle: *mut c_void) -> c_int;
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
        Arc::new(WindowsEventInjector::default()),
    )
}

fn object_name(object: *mut c_void) -> Option<String> {
    if object.is_null() {
        return None;
    }
    let mut buffer = [0u16; 256];
    let mut needed = 0u32;
    // SAFETY: `object` is a live handle and `buffer` is a writable UTF-16
    // buffer of `buffer.len() * 2` bytes.
    let ok = unsafe {
        GetUserObjectInformationW(
            object,
            UOI_NAME,
            buffer.as_mut_ptr().cast(),
            (buffer.len() * size_of::<u16>()) as u32,
            &mut needed,
        )
    };
    if ok == 0 {
        return None;
    }
    let length = buffer
        .iter()
        .position(|unit| *unit == 0)
        .unwrap_or(buffer.len());
    String::from_utf16(&buffer[..length]).ok()
}

fn on_interactive_window_station() -> bool {
    // SAFETY: read-only handle queries; both handles are owned by the process
    // and must not be closed.
    let (station, desktop) = unsafe {
        (
            GetProcessWindowStation(),
            GetThreadDesktop(GetCurrentThreadId()),
        )
    };
    let station_ok = object_name(station).is_some_and(|name| name.eq_ignore_ascii_case("WinSta0"));
    let desktop_ok = object_name(desktop).is_some_and(|name| name.eq_ignore_ascii_case("Default"));
    station_ok && desktop_ok
}

fn input_desktop_name() -> Option<String> {
    // SAFETY: read-only desktop handle; it is closed exactly once below.
    let desktop = unsafe { OpenInputDesktop(0, 0, DESKTOP_READOBJECTS) };
    if desktop.is_null() {
        return None;
    }
    let name = object_name(desktop);
    // SAFETY: `desktop` came from `OpenInputDesktop` and is closed once here.
    unsafe { CloseDesktop(desktop) };
    name
}

fn on_default_input_desktop() -> bool {
    input_desktop_name().is_some_and(|name| name.eq_ignore_ascii_case("Default"))
}

/// The last sub-authority of the process token integrity SID.
fn process_integrity_rid() -> Option<u32> {
    // SAFETY: every call below is a read-only token query. The token handle is
    // closed exactly once, and the SID is read only within the returned buffer.
    unsafe {
        let mut token: *mut c_void = ptr::null_mut();
        if OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token) == 0 {
            return None;
        }
        let mut buffer = TokenBuffer([0u8; 256]);
        let mut needed = 0u32;
        let ok = GetTokenInformation(
            token,
            TOKEN_INTEGRITY_LEVEL,
            buffer.0.as_mut_ptr().cast(),
            buffer.0.len() as u32,
            &mut needed,
        );
        CloseHandle(token);
        if ok == 0 {
            return None;
        }
        // TOKEN_MANDATORY_LABEL starts with SID_AND_ATTRIBUTES, whose first
        // field is the SID pointer.
        let sid = *buffer.0.as_ptr().cast::<*mut c_void>();
        if sid.is_null() {
            return None;
        }
        let sid_bytes = sid.cast::<u8>();
        // SID layout: revision, sub-authority count, 6-byte authority, then
        // the sub-authorities as little-endian u32 values.
        let revision = *sid_bytes;
        let count = *sid_bytes.add(1) as usize;
        if revision != 1 || count == 0 {
            return None;
        }
        let last = sid_bytes
            .add(8)
            .add((count - 1) * size_of::<u32>())
            .cast::<u32>();
        Some(*last)
    }
}

/// Read-only Windows gate probing.
pub(crate) struct SystemPermissionProber;

impl PermissionProber for SystemPermissionProber {
    fn permission_state(&self, permission: WindowsPermission) -> PermissionState {
        match permission {
            // Windows Graphics Capture needs a user-mediated capture agreement
            // that cannot be observed without starting a capture session. The
            // probe does not start one, so it does not guess.
            WindowsPermission::ScreenCapture => PermissionState::NotDetermined,
            // UI Automation has no read-only "may I access another process"
            // probe; cross-process access is decided per element and bounded by
            // the integrity level. The probe does not guess.
            WindowsPermission::UiAutomation => PermissionState::NotDetermined,
            WindowsPermission::InputInjection => {
                if !on_interactive_window_station() {
                    return PermissionState::Denied;
                }
                if on_default_input_desktop() {
                    PermissionState::Granted
                } else {
                    // The secure desktop or another desktop owns the input
                    // queue. Input injection is not available to us.
                    PermissionState::Restricted
                }
            }
            WindowsPermission::IntegrityLevel => {
                if !on_interactive_window_station() {
                    return PermissionState::Restricted;
                }
                if !on_default_input_desktop() {
                    // Never touch the secure desktop: report the boundary.
                    return PermissionState::Restricted;
                }
                match process_integrity_rid() {
                    Some(rid) if rid >= SECURITY_MANDATORY_MEDIUM_RID => PermissionState::Granted,
                    // Low and untrusted processes cannot drive normal windows.
                    Some(rid) if rid >= SECURITY_MANDATORY_LOW_RID => PermissionState::Restricted,
                    Some(_) => PermissionState::Restricted,
                    None => PermissionState::NotDetermined,
                }
            }
        }
    }
}

/// Live geometry of the interactive virtual desktop.
pub(crate) struct SystemDisplayProvider;

impl DisplayProvider for SystemDisplayProvider {
    fn desktop_geometry(&self) -> Result<DisplayGeometry, WindowsBackendError> {
        if !on_interactive_window_station() {
            return Err(WindowsBackendError::NotConnected);
        }
        if !on_default_input_desktop() {
            // The platform forbids input on the secure desktop, and this
            // backend never switches to it.
            return Err(WindowsBackendError::PlatformBlocked);
        }
        // SAFETY: read-only metric queries.
        let (origin_x, origin_y, width, height) = unsafe {
            (
                GetSystemMetrics(SM_XVIRTUALSCREEN),
                GetSystemMetrics(SM_YVIRTUALSCREEN),
                GetSystemMetrics(SM_CXVIRTUALSCREEN),
                GetSystemMetrics(SM_CYVIRTUALSCREEN),
            )
        };
        if width <= 0 || height <= 0 {
            return Err(WindowsBackendError::NotConnected);
        }
        Ok(DisplayGeometry {
            origin_x,
            origin_y,
            width: width as u32,
            height: height as u32,
        })
    }
}

#[derive(Debug, Default, Clone, Copy)]
struct HeldInput {
    mouse: Option<DisplayPoint>,
    key: Option<VirtualKey>,
}

/// Real event injector built on the public `SendInput` API.
pub(crate) struct WindowsEventInjector {
    held: Mutex<HeldInput>,
}

impl Default for WindowsEventInjector {
    fn default() -> Self {
        Self {
            held: Mutex::new(HeldInput::default()),
        }
    }
}

impl WindowsEventInjector {
    fn held(&self) -> MutexGuard<'_, HeldInput> {
        self.held
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    fn hold_mouse(&self, point: DisplayPoint) {
        self.held().mouse = Some(point);
    }

    fn hold_key(&self, key: VirtualKey) {
        self.held().key = Some(key);
    }

    fn mouse_move(point: DisplayPoint) -> Input {
        let (dx, dy) = normalize_point(point);
        Input {
            kind: INPUT_MOUSE,
            data: InputData {
                mouse: MouseInput {
                    dx,
                    dy,
                    mouse_data: 0,
                    flags: MOUSEEVENTF_MOVE | MOUSEEVENTF_ABSOLUTE | MOUSEEVENTF_VIRTUALDESK,
                    time: 0,
                    extra_info: 0,
                },
            },
        }
    }

    fn mouse_button(down: bool) -> Input {
        let flags = if down {
            MOUSEEVENTF_LEFTDOWN
        } else {
            MOUSEEVENTF_LEFTUP
        };
        Input {
            kind: INPUT_MOUSE,
            data: InputData {
                mouse: MouseInput {
                    dx: 0,
                    dy: 0,
                    mouse_data: 0,
                    flags,
                    time: 0,
                    extra_info: 0,
                },
            },
        }
    }

    fn key_event(key: VirtualKey, up: bool) -> Input {
        let mut flags = 0;
        if key.extended {
            flags |= KEYEVENTF_EXTENDEDKEY;
        }
        if up {
            flags |= KEYEVENTF_KEYUP;
        }
        Input {
            kind: INPUT_KEYBOARD,
            data: InputData {
                keyboard: KeyboardInput {
                    virtual_key: key.virtual_key,
                    scan_code: 0,
                    flags,
                    time: 0,
                    extra_info: 0,
                },
            },
        }
    }

    fn unicode_event(unit: u16, up: bool) -> Input {
        let mut flags = KEYEVENTF_UNICODE;
        if up {
            flags |= KEYEVENTF_KEYUP;
        }
        Input {
            kind: INPUT_KEYBOARD,
            data: InputData {
                keyboard: KeyboardInput {
                    virtual_key: 0,
                    scan_code: unit,
                    flags,
                    time: 0,
                    extra_info: 0,
                },
            },
        }
    }

    fn send(inputs: &[Input]) -> Result<(), WindowsBackendError> {
        if inputs.is_empty() {
            return Ok(());
        }
        let count = inputs.len();
        // SAFETY: `inputs` is a live slice of `count` initialised `INPUT`
        // values and `size` is the exact layout size of one `INPUT`.
        let sent = unsafe { SendInput(count as u32, inputs.as_ptr(), size_of::<Input>() as c_int) };
        if sent == count as u32 {
            // The whole sequence was inserted. The effect is not observed.
            Ok(())
        } else {
            // A partial insertion means the event may or may not have crossed
            // the boundary. Never claim a no-effect outcome.
            Err(WindowsBackendError::TransportFailure)
        }
    }
}

/// Map an absolute desktop pixel to the 0..65535 absolute input space.
fn normalize_point(point: DisplayPoint) -> (i32, i32) {
    // SAFETY: read-only metric queries.
    let (origin_x, origin_y, width, height) = unsafe {
        (
            GetSystemMetrics(SM_XVIRTUALSCREEN),
            GetSystemMetrics(SM_YVIRTUALSCREEN),
            GetSystemMetrics(SM_CXVIRTUALSCREEN),
            GetSystemMetrics(SM_CYVIRTUALSCREEN),
        )
    };
    (
        normalize_axis(point.x, origin_x, width),
        normalize_axis(point.y, origin_y, height),
    )
}

fn normalize_axis(value: i32, origin: c_int, extent: c_int) -> i32 {
    if extent <= 1 {
        return 0;
    }
    let max = i64::from(extent) - 1;
    let relative = i64::from(value) - i64::from(origin);
    let clamped = relative.clamp(0, max);
    ((clamped * 65_535) / max) as i32
}

impl EventInjector for WindowsEventInjector {
    fn click(&self, point: DisplayPoint) -> Result<(), WindowsBackendError> {
        let inputs = [
            Self::mouse_move(point),
            Self::mouse_button(true),
            Self::mouse_button(false),
        ];
        if let Err(error) = Self::send(&inputs) {
            // The down event may have been inserted even though the sequence
            // did not complete. Record it so a later cancellation can release.
            self.hold_mouse(point);
            return Err(error);
        }
        Ok(())
    }

    fn drag(&self, from: DisplayPoint, to: DisplayPoint) -> Result<(), WindowsBackendError> {
        let mut inputs = Vec::with_capacity((DRAG_STEPS as usize) + 3);
        inputs.push(Self::mouse_move(from));
        inputs.push(Self::mouse_button(true));
        for step in 1..=DRAG_STEPS {
            let progress = f64::from(step) / f64::from(DRAG_STEPS);
            let point = DisplayPoint {
                x: interpolate(from.x, to.x, progress),
                y: interpolate(from.y, to.y, progress),
            };
            inputs.push(Self::mouse_move(point));
        }
        inputs.push(Self::mouse_button(false));
        if let Err(error) = Self::send(&inputs) {
            self.hold_mouse(to);
            return Err(error);
        }
        Ok(())
    }

    fn text(&self, text: &str) -> Result<(), WindowsBackendError> {
        let units: Vec<u16> = text.encode_utf16().collect();
        let mut inputs = Vec::with_capacity(units.len() * 2);
        for unit in units {
            inputs.push(Self::unicode_event(unit, false));
            inputs.push(Self::unicode_event(unit, true));
        }
        Self::send(&inputs)
    }

    fn key(&self, key: VirtualKey) -> Result<(), WindowsBackendError> {
        let inputs = [Self::key_event(key, false), Self::key_event(key, true)];
        if let Err(error) = Self::send(&inputs) {
            self.hold_key(key);
            return Err(error);
        }
        Ok(())
    }

    fn release_held(&self) -> Result<(), WindowsBackendError> {
        let (mouse, key) = {
            let held = self.held();
            (held.mouse, held.key)
        };
        if mouse.is_none() && key.is_none() {
            // Nothing held is a truthful confirmation: there is no input to
            // release and none was released.
            return Ok(());
        }
        let mut inputs = Vec::with_capacity(4);
        if let Some(point) = mouse {
            inputs.push(Self::mouse_move(point));
            inputs.push(Self::mouse_button(false));
        }
        if let Some(key) = key {
            inputs.push(Self::key_event(key, true));
        }
        Self::send(&inputs)?;
        let mut held = self.held();
        held.mouse = None;
        held.key = None;
        Ok(())
    }
}

fn interpolate(from: i32, to: i32, progress: f64) -> i32 {
    let value = f64::from(from) + (f64::from(to) - f64::from(from)) * progress;
    value.round() as i32
}
