//! Native macOS mirror surface backed by AppKit.
//!
//! The surface owns presentation state only. [`MirrorCarrier`] and, behind it,
//! the daemon remain the sole authority for device, session, claim, fence,
//! grant, frame sequence, credit and transform validation. The surface never
//! mints or advances any of them.
//!
//! Frames live only in memory. Pending human gestures are bounded, tagged with
//! the frame sequence that was on screen when the gesture happened, and are
//! dropped whenever the surface is invalidated. Window close, device/session
//! change, disconnect, daemon fence refusal and human takeover all clear the
//! displayed frame, seal the gesture queue and revoke the carrier, so this
//! process can no longer reach the daemon's input route through this surface.
//!
//! The only input source is the surface's own AppKit view, which receives
//! window-local mouse events from the window server. There is no public method
//! that injects an input, and no host-wide pointer or keyboard API is used.

use std::{
    collections::VecDeque,
    sync::{Arc, Mutex},
};

use mgo_core::phase1::observation::{DisplayTransform, ScreenRotation};
use thiserror::Error;

use crate::{MirrorCarrier, MirrorError, MirrorFrame, MirrorInput, MirrorRpc, OperationResult};

/// Upper bound on gestures waiting for the next [`NativeMirrorSurface::pump`].
const MAX_PENDING_INPUTS: usize = 32;

#[derive(Debug, Error, Clone, PartialEq, Eq)]
pub enum NativeSurfaceError {
    #[error("mirror carrier failed: {0}")]
    Mirror(#[from] MirrorError),
    #[error("native macOS surface is unavailable on this target")]
    Unavailable,
    #[error("AppKit surface operation failed")]
    NativeFailure,
    #[error("the surface has no current frame for input")]
    NoFrame,
    #[error("the gesture was made against a frame that is no longer displayed")]
    StaleFrame,
    #[error("input coordinate is outside the current presentation viewport")]
    InputOutsideViewport,
    #[error("the surface was invalidated: {0:?}")]
    Invalidated(SurfaceLifecycle),
}

/// Presentation lifecycle. Every state other than `Open` is terminal: a new
/// surface must be opened over a freshly opened carrier.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SurfaceLifecycle {
    Open,
    /// The user closed the window, or the owner called `close`.
    Closed,
    /// The selected device or session changed, or the daemon reported it stale.
    SessionChanged,
    /// The daemon transport failed; any in-flight outcome is unknown.
    Disconnected,
    /// A human took over the device outside this surface.
    HumanTakeover,
    /// The daemon refused on fence, claim or grant grounds.
    Fenced,
    /// Any other failure. The surface fails closed.
    Failed,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SurfaceInputResult {
    Accepted(Box<OperationResult>),
    /// The first window-local gesture requested a daemon-mediated takeover.
    /// It was not sent to the device; render a fresh frame before input.
    TakeoverAccepted,
    Rejected(NativeSurfaceError),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum GestureAction {
    Tap { x: u32, y: u32 },
    Swipe { x1: u32, y1: u32, x2: u32, y2: u32 },
}

/// One window-local human gesture in presentation-rect coordinates.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Gesture {
    frame_sequence: u64,
    action: GestureAction,
    view_width: u32,
    view_height: u32,
}

#[derive(Debug, Default)]
struct QueueState {
    pending: VecDeque<Gesture>,
    sealed: bool,
    window_closed: bool,
    overflowed: u64,
}

/// Bounded gesture queue shared with the native view callback.
#[derive(Debug, Default)]
struct GestureQueue {
    state: Mutex<QueueState>,
}

impl GestureQueue {
    fn push(&self, gesture: Gesture) {
        let Ok(mut state) = self.state.lock() else {
            return;
        };
        if state.sealed || state.window_closed {
            return;
        }
        if state.pending.len() >= MAX_PENDING_INPUTS {
            state.overflowed = state.overflowed.saturating_add(1);
            return;
        }
        state.pending.push_back(gesture);
    }

    fn mark_window_closed(&self) {
        if let Ok(mut state) = self.state.lock() {
            state.window_closed = true;
            state.pending.clear();
        }
    }

    fn window_closed(&self) -> bool {
        // A poisoned lock is treated as closed: fail closed.
        self.state
            .lock()
            .map(|state| state.window_closed)
            .unwrap_or(true)
    }

    fn take(&self) -> Vec<Gesture> {
        self.state
            .lock()
            .map(|mut state| state.pending.drain(..).collect())
            .unwrap_or_default()
    }

    fn seal(&self) {
        if let Ok(mut state) = self.state.lock() {
            state.sealed = true;
            state.pending.clear();
        }
    }
}

/// Crate-private handle through which a presenter reports window-local human
/// gestures. It cannot be constructed outside this crate.
#[derive(Clone)]
pub(crate) struct GestureSink {
    queue: Arc<GestureQueue>,
}

impl GestureSink {
    pub(crate) fn tap(&self, frame_sequence: u64, x: u32, y: u32, view: (u32, u32)) {
        self.push(frame_sequence, GestureAction::Tap { x, y }, view);
    }

    pub(crate) fn swipe(
        &self,
        frame_sequence: u64,
        from: (u32, u32),
        to: (u32, u32),
        view: (u32, u32),
    ) {
        let action = GestureAction::Swipe {
            x1: from.0,
            y1: from.1,
            x2: to.0,
            y2: to.1,
        };
        self.push(frame_sequence, action, view);
    }

    pub(crate) fn window_closed(&self) {
        self.queue.mark_window_closed();
    }

    fn push(&self, frame_sequence: u64, action: GestureAction, view: (u32, u32)) {
        self.queue.push(Gesture {
            frame_sequence,
            action,
            view_width: view.0,
            view_height: view.1,
        });
    }
}

/// Presentation backend. Crate-private so no external caller can substitute
/// a presenter and gain a programmatic gesture source.
pub(crate) trait Presenter {
    /// Display the frame. Bytes must stay in memory.
    fn present(&mut self, frame: &MirrorFrame) -> Result<(), NativeSurfaceError>;
    /// Drop any displayed pixels.
    fn clear(&mut self);
    /// Close the window and detach the gesture callback.
    fn close(&mut self);
    /// Service native window events for up to `wait_ms`.
    fn pump_events(&mut self, _wait_ms: u32) {}
}

/// A native window presenting the same-session carrier's latest frame and
/// forwarding window-local human gestures as frame-bound device inputs.
///
/// There is deliberately no method that injects an input, and no way to
/// substitute the presenter from outside this crate:
///
/// ```compile_fail
/// let _ = mgo_mirror::NativeMirrorSurface::<mgo_mirror::LoopbackRpc>::with_presenter;
/// ```
pub struct NativeMirrorSurface<R> {
    carrier: MirrorCarrier<R>,
    presenter: Box<dyn Presenter>,
    queue: Arc<GestureQueue>,
    latest: Option<MirrorFrame>,
    lifecycle: SurfaceLifecycle,
}

impl<R: MirrorRpc> NativeMirrorSurface<R> {
    /// Create and show one AppKit window for an already-opened carrier.
    ///
    /// Must be called on the process main thread of a macOS GUI session; the
    /// native side fails closed otherwise. On other targets this returns
    /// [`NativeSurfaceError::Unavailable`] and the carrier is revoked.
    pub fn open_appkit(
        mut carrier: MirrorCarrier<R>,
        title: &str,
    ) -> Result<Self, NativeSurfaceError> {
        let queue = Arc::new(GestureQueue::default());
        let sink = GestureSink {
            queue: queue.clone(),
        };
        match appkit::AppKitPresenter::open(title, sink) {
            Ok(presenter) => Ok(Self::assemble(carrier, Box::new(presenter), queue)),
            Err(error) => {
                carrier.revoke();
                Err(error)
            }
        }
    }

    #[cfg(test)]
    pub(crate) fn with_presenter(
        carrier: MirrorCarrier<R>,
        make: impl FnOnce(GestureSink) -> Box<dyn Presenter>,
    ) -> Self {
        let queue = Arc::new(GestureQueue::default());
        let presenter = make(GestureSink {
            queue: queue.clone(),
        });
        Self::assemble(carrier, presenter, queue)
    }

    fn assemble(
        carrier: MirrorCarrier<R>,
        presenter: Box<dyn Presenter>,
        queue: Arc<GestureQueue>,
    ) -> Self {
        Self {
            carrier,
            presenter,
            queue,
            latest: None,
            lifecycle: SurfaceLifecycle::Open,
        }
    }

    pub fn lifecycle(&self) -> SurfaceLifecycle {
        self.lifecycle
    }

    pub fn carrier(&self) -> &MirrorCarrier<R> {
        &self.carrier
    }

    /// Sequence of the frame currently on screen, if any.
    pub fn displayed_sequence(&self) -> Option<u64> {
        self.latest.as_ref().map(|frame| frame.token().sequence)
    }

    /// Service native window events for up to `wait_ms` milliseconds. Must be
    /// called from the main thread that opened the window.
    pub fn pump_events(&mut self, wait_ms: u32) {
        if self.lifecycle == SurfaceLifecycle::Open {
            self.presenter.pump_events(wait_ms);
        }
        self.observe_window_close();
    }

    /// Pull one frame from the daemon and display it. Any carrier or native
    /// failure invalidates the surface (fail closed).
    pub fn render_next(&mut self) -> Result<u64, NativeSurfaceError> {
        self.observe_window_close();
        self.ensure_open()?;
        let frame = match self.carrier.next_frame() {
            Ok(frame) => frame,
            Err(error) => {
                self.invalidate(lifecycle_for(&error));
                return Err(error.into());
            }
        };
        // Replace the previous frame before presenting, so a failed present
        // never leaves an older frame eligible for input.
        self.latest = None;
        if let Err(error) = self.presenter.present(&frame) {
            self.invalidate(SurfaceLifecycle::Failed);
            return Err(error);
        }
        let sequence = frame.token().sequence;
        self.latest = Some(frame);
        Ok(sequence)
    }

    /// Submit pending window gestures against the frame currently displayed.
    ///
    /// At most one gesture is forwarded per displayed frame: once a gesture
    /// has been sent, the phone may have changed, so every later gesture in
    /// the same batch is refused until a new frame is rendered. A gesture made
    /// against an older frame is refused, never retargeted.
    pub fn pump(&mut self) -> Vec<SurfaceInputResult> {
        self.observe_window_close();
        if self.lifecycle != SurfaceLifecycle::Open {
            return Vec::new();
        }
        let pending = self.queue.take();
        let mut results = Vec::with_capacity(pending.len());
        for gesture in pending {
            results.push(self.submit_one(gesture));
        }
        results
    }

    fn submit_one(&mut self, gesture: Gesture) -> SurfaceInputResult {
        if self.lifecycle != SurfaceLifecycle::Open {
            return SurfaceInputResult::Rejected(NativeSurfaceError::Invalidated(self.lifecycle));
        }
        let Some(frame) = self.latest.clone() else {
            return SurfaceInputResult::Rejected(NativeSurfaceError::NoFrame);
        };
        if gesture.frame_sequence != frame.token().sequence {
            return SurfaceInputResult::Rejected(NativeSurfaceError::StaleFrame);
        }
        let action = match map_gesture(&gesture, &frame.metadata().display_transform) {
            Ok(action) => action,
            Err(error) => return SurfaceInputResult::Rejected(error),
        };
        if self.carrier.binding().grant_id.is_none() {
            // A first window-local gesture is a takeover request, never a
            // device action. The daemon verifies presence, fences AI and
            // returns a fresh server-issued grant.
            match self.carrier.request_takeover() {
                Ok(()) => {
                    self.latest = None;
                    self.presenter.clear();
                    return SurfaceInputResult::TakeoverAccepted;
                }
                Err(error) => return SurfaceInputResult::Rejected(error.into()),
            }
        }
        // The frame is consumed by this attempt whatever the outcome. Its
        // pixels may stay on screen, but it is no longer eligible for input.
        self.latest = None;
        match self.carrier.submit_input(&frame, action) {
            Ok(result) => SurfaceInputResult::Accepted(Box::new(result)),
            Err(error) => {
                if invalidates(&error) {
                    self.invalidate(lifecycle_for(&error));
                }
                SurfaceInputResult::Rejected(error.into())
            }
        }
    }

    /// Clear the frame, seal gesture input, revoke the carrier and close the
    /// window. Idempotent; the first terminal reason is kept.
    pub fn invalidate(&mut self, lifecycle: SurfaceLifecycle) {
        self.latest = None;
        self.queue.seal();
        self.carrier.revoke();
        self.presenter.clear();
        self.presenter.close();
        if self.lifecycle == SurfaceLifecycle::Open {
            self.lifecycle = if lifecycle == SurfaceLifecycle::Open {
                SurfaceLifecycle::Closed
            } else {
                lifecycle
            };
        }
    }

    pub fn close(&mut self) {
        self.invalidate(SurfaceLifecycle::Closed);
    }

    /// The selected device or session changed (for example, the user switched
    /// phones). Open a new carrier and surface for the new selection.
    pub fn session_changed(&mut self) {
        self.invalidate(SurfaceLifecycle::SessionChanged);
    }

    pub fn disconnected(&mut self) {
        self.invalidate(SurfaceLifecycle::Disconnected);
    }

    pub fn human_takeover(&mut self) {
        self.invalidate(SurfaceLifecycle::HumanTakeover);
    }

    fn observe_window_close(&mut self) {
        if self.lifecycle == SurfaceLifecycle::Open && self.queue.window_closed() {
            self.invalidate(SurfaceLifecycle::Closed);
        }
    }

    fn ensure_open(&self) -> Result<(), NativeSurfaceError> {
        if self.lifecycle == SurfaceLifecycle::Open {
            Ok(())
        } else {
            Err(NativeSurfaceError::Invalidated(self.lifecycle))
        }
    }
}

impl<R> Drop for NativeMirrorSurface<R> {
    fn drop(&mut self) {
        self.latest = None;
        self.queue.seal();
        self.carrier.revoke();
        self.presenter.clear();
        self.presenter.close();
    }
}

fn lifecycle_for(error: &MirrorError) -> SurfaceLifecycle {
    match error {
        MirrorError::Transport(_) => SurfaceLifecycle::Disconnected,
        MirrorError::StaleSession => SurfaceLifecycle::SessionChanged,
        MirrorError::HumanActionNotAuthorized => SurfaceLifecycle::Fenced,
        MirrorError::Remote(code) => match code.as_str() {
            "stale_session" | "unknown_device" => SurfaceLifecycle::SessionChanged,
            "stale_fence" | "stale_claim" | "human_action_not_authorized" => {
                SurfaceLifecycle::Fenced
            }
            _ => SurfaceLifecycle::Failed,
        },
        MirrorError::Revoked => SurfaceLifecycle::Closed,
        _ => SurfaceLifecycle::Failed,
    }
}

/// Whether an input-route error ends the surface. A local stale or foreign
/// frame only consumes the gesture; everything else, including an unknown
/// transport outcome, fails closed.
fn invalidates(error: &MirrorError) -> bool {
    !matches!(error, MirrorError::StaleFrame | MirrorError::ForeignFrame)
}

/// Map a presentation-rect gesture to device-domain coordinates using only the
/// daemon-supplied transform of the exact frame on screen.
fn map_gesture(
    gesture: &Gesture,
    transform: &DisplayTransform,
) -> Result<MirrorInput, NativeSurfaceError> {
    let view = (gesture.view_width, gesture.view_height);
    match gesture.action {
        GestureAction::Tap { x, y } => {
            let (x, y) = map_point((x, y), view, transform)?;
            Ok(MirrorInput::Tap { x, y })
        }
        GestureAction::Swipe { x1, y1, x2, y2 } => {
            let (x1, y1) = map_point((x1, y1), view, transform)?;
            let (x2, y2) = map_point((x2, y2), view, transform)?;
            Ok(MirrorInput::Swipe { x1, y1, x2, y2 })
        }
    }
}

/// View point -> presentation viewport (scale) -> device (offset, rotation).
///
/// Rotation is interpreted as the presentation being the device screen rotated
/// clockwise by `rotation`; the presentation viewport then has the rotated
/// device dimensions. The daemon still validates the result.
fn map_point(
    point: (u32, u32),
    view: (u32, u32),
    transform: &DisplayTransform,
) -> Result<(u32, u32), NativeSurfaceError> {
    let (view_width, view_height) = view;
    if view_width == 0
        || view_height == 0
        || point.0 >= view_width
        || point.1 >= view_height
        || transform.viewport_width == 0
        || transform.viewport_height == 0
        || transform.device_width == 0
        || transform.device_height == 0
    {
        return Err(NativeSurfaceError::InputOutsideViewport);
    }
    // Floor scaling keeps the last view pixel inside the last viewport pixel.
    let px = u64::from(point.0) * u64::from(transform.viewport_width) / u64::from(view_width);
    let py = u64::from(point.1) * u64::from(transform.viewport_height) / u64::from(view_height);
    let x = px as i64 + i64::from(transform.offset_x);
    let y = py as i64 + i64::from(transform.offset_y);
    let device_width = i64::from(transform.device_width);
    let device_height = i64::from(transform.device_height);
    let (x, y) = match transform.rotation {
        ScreenRotation::Degrees0 => (x, y),
        ScreenRotation::Degrees90 => (device_width - 1 - y, x),
        ScreenRotation::Degrees180 => (device_width - 1 - x, device_height - 1 - y),
        ScreenRotation::Degrees270 => (y, device_height - 1 - x),
    };
    if x < 0 || y < 0 || x >= device_width || y >= device_height {
        return Err(NativeSurfaceError::InputOutsideViewport);
    }
    Ok((x as u32, y as u32))
}

#[cfg(target_os = "macos")]
mod appkit {
    use std::ffi::{CString, c_char, c_void};
    use std::sync::Arc;

    use super::{GestureSink, NativeSurfaceError, Presenter};
    use crate::MirrorFrame;

    const EVENT_TAP: u32 = 0;
    const EVENT_SWIPE: u32 = 1;
    const EVENT_WINDOW_CLOSED: u32 = 2;

    type EventCallback = extern "C" fn(*mut c_void, u32, u64, u32, u32, u32, u32, u32, u32);

    unsafe extern "C" {
        fn mgo_mirror_surface_open(
            title: *const c_char,
            callback: EventCallback,
            context: *mut c_void,
        ) -> *mut c_void;
        fn mgo_mirror_surface_render(
            handle: *mut c_void,
            sequence: u64,
            bytes: *const u8,
            length: usize,
            width: u32,
            height: u32,
            codec: *const c_char,
        ) -> i32;
        fn mgo_mirror_surface_clear(handle: *mut c_void);
        fn mgo_mirror_surface_close(handle: *mut c_void);
        fn mgo_mirror_app_pump(wait_ms: u32);
    }

    pub(super) struct AppKitPresenter {
        handle: *mut c_void,
        context: *const GestureSink,
    }

    impl AppKitPresenter {
        pub(super) fn open(title: &str, sink: GestureSink) -> Result<Self, NativeSurfaceError> {
            let title = CString::new(title).map_err(|_| NativeSurfaceError::NativeFailure)?;
            let context = Arc::into_raw(Arc::new(sink));
            // SAFETY: `context` stays alive until after the native side has
            // detached the callback in `close`.
            let handle = unsafe {
                mgo_mirror_surface_open(title.as_ptr(), on_event, context as *mut c_void)
            };
            if handle.is_null() {
                // SAFETY: the native side did not retain the context.
                drop(unsafe { Arc::from_raw(context) });
                return Err(NativeSurfaceError::NativeFailure);
            }
            Ok(Self { handle, context })
        }
    }

    impl Presenter for AppKitPresenter {
        fn present(&mut self, frame: &MirrorFrame) -> Result<(), NativeSurfaceError> {
            if self.handle.is_null() {
                return Err(NativeSurfaceError::NativeFailure);
            }
            let metadata = frame.metadata();
            let codec = CString::new(metadata.codec_format.as_str())
                .map_err(|_| NativeSurfaceError::NativeFailure)?;
            // SAFETY: the pixel slice outlives this synchronous call; the
            // native side copies it into an in-memory NSData.
            let status = unsafe {
                mgo_mirror_surface_render(
                    self.handle,
                    frame.token().sequence,
                    frame.pixels().as_ptr(),
                    frame.pixels().len(),
                    metadata.width,
                    metadata.height,
                    codec.as_ptr(),
                )
            };
            if status == 0 {
                Ok(())
            } else {
                Err(NativeSurfaceError::NativeFailure)
            }
        }

        fn clear(&mut self) {
            if !self.handle.is_null() {
                // SAFETY: live handle from `mgo_mirror_surface_open`.
                unsafe { mgo_mirror_surface_clear(self.handle) };
            }
        }

        fn close(&mut self) {
            if !self.handle.is_null() {
                // SAFETY: live handle; the native side detaches the callback
                // before returning and releases the handle.
                unsafe { mgo_mirror_surface_close(self.handle) };
                self.handle = std::ptr::null_mut();
            }
            if !self.context.is_null() {
                // SAFETY: the callback is detached, so no native reference
                // to the context remains.
                drop(unsafe { Arc::from_raw(self.context) });
                self.context = std::ptr::null();
            }
        }

        fn pump_events(&mut self, wait_ms: u32) {
            if !self.handle.is_null() {
                // SAFETY: main-thread check happens on the native side.
                unsafe { mgo_mirror_app_pump(wait_ms) };
            }
        }
    }

    impl Drop for AppKitPresenter {
        fn drop(&mut self) {
            self.close();
        }
    }

    /// Receives only gestures delivered to the mirror's own view.
    #[allow(clippy::too_many_arguments)]
    extern "C" fn on_event(
        context: *mut c_void,
        kind: u32,
        sequence: u64,
        x1: u32,
        y1: u32,
        x2: u32,
        y2: u32,
        view_width: u32,
        view_height: u32,
    ) {
        if context.is_null() {
            return;
        }
        // SAFETY: context is the `Arc<GestureSink>` raw pointer that remains
        // valid until `close` has detached this callback.
        let sink = unsafe { &*(context as *const GestureSink) };
        let view = (view_width, view_height);
        match kind {
            EVENT_TAP => sink.tap(sequence, x1, y1, view),
            EVENT_SWIPE => sink.swipe(sequence, (x1, y1), (x2, y2), view),
            EVENT_WINDOW_CLOSED => sink.window_closed(),
            _ => {}
        }
    }
}

#[cfg(not(target_os = "macos"))]
mod appkit {
    use super::{GestureSink, NativeSurfaceError, Presenter};
    use crate::MirrorFrame;

    pub(super) struct AppKitPresenter;

    impl AppKitPresenter {
        pub(super) fn open(_title: &str, _sink: GestureSink) -> Result<Self, NativeSurfaceError> {
            Err(NativeSurfaceError::Unavailable)
        }
    }

    impl Presenter for AppKitPresenter {
        fn present(&mut self, _frame: &MirrorFrame) -> Result<(), NativeSurfaceError> {
            Err(NativeSurfaceError::Unavailable)
        }
        fn clear(&mut self) {}
        fn close(&mut self) {}
    }
}

#[cfg(test)]
mod tests;
