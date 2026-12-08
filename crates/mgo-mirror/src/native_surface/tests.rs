//! Deterministic, headless tests for the native mirror surface.
//!
//! No test opens an AppKit window, touches a device or the network, or writes
//! files. A fake daemon RPC and a fake presenter stand in for the daemon route
//! and the window; gestures enter only through the crate-private sink that the
//! AppKit view callback uses.

use std::{cell::RefCell, rc::Rc, sync::Weak};

use serde_json::{Value, json};

use super::*;
#[path = "../../tests/support/fake_daemon.rs"]
mod fake_daemon;
use crate::{MirrorCarrier, MirrorError, MirrorFrame};
use fake_daemon::{FakeDaemon, bridge_response, frame_response, input_response, transform_json};
use mgo_core::phase1::identity::{DeviceId, SessionId, TransformGeneration};

// ---------------------------------------------------------------- fakes ----

#[derive(Clone, Copy, PartialEq, Eq)]
enum FrameMode {
    Ok,
    Transport,
    ForeignSession,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum InputMode {
    Accept,
    StaleFence,
    Transport,
}

struct RpcState {
    grant_id: Option<&'static str>,
    next_sequence: u64,
    frame_mode: FrameMode,
    input_mode: InputMode,
    transform: Value,
    requests: Vec<Value>,
    /// Timeout budget each request was given.
    budgets: Vec<std::time::Duration>,
}

impl RpcState {
    fn count(&self, op: &str) -> usize {
        self.requests
            .iter()
            .filter(|request| request["op"] == op)
            .count()
    }
}

#[derive(Clone)]
struct FakeRpc(Rc<RefCell<RpcState>>);

impl FakeRpc {
    fn new(grant_id: Option<&'static str>) -> Self {
        Self(Rc::new(RefCell::new(RpcState {
            grant_id,
            next_sequence: 7,
            frame_mode: FrameMode::Ok,
            input_mode: InputMode::Accept,
            transform: transform_json(),
            requests: Vec::new(),
            budgets: Vec::new(),
        })))
    }
}

impl MirrorRpc for FakeRpc {
    fn call(&mut self, request: Value) -> Result<Value, String> {
        self.0
            .borrow_mut()
            .budgets
            .push(std::time::Duration::from_secs(5));
        self.dispatch(request)
    }

    fn call_with_timeout(
        &mut self,
        request: Value,
        timeout: std::time::Duration,
    ) -> Result<Value, String> {
        self.0.borrow_mut().budgets.push(timeout);
        self.dispatch(request)
    }
}

impl FakeRpc {
    fn dispatch(&mut self, request: Value) -> Result<Value, String> {
        let mut state = self.0.borrow_mut();
        state.requests.push(request.clone());
        match request["op"].as_str() {
            Some("bridge_open") => Ok(bridge_response(state.grant_id)),
            Some("human_takeover") => {
                state.grant_id = Some("grant-1");
                Ok(json!({"ok": true, "data": {"takeover": "accepted"}}))
            }
            Some("frame_next") => match state.frame_mode {
                FrameMode::Transport => Err("connection reset".into()),
                mode => {
                    let sequence = state.next_sequence;
                    state.next_sequence += 1;
                    let session = if mode == FrameMode::ForeignSession {
                        "session-2"
                    } else {
                        "session-1"
                    };
                    Ok(frame_response(sequence, session, state.transform.clone()))
                }
            },
            Some("frame_input") => match state.input_mode {
                InputMode::Accept => Ok(input_response()),
                InputMode::StaleFence => {
                    Ok(json!({"ok": false, "data": {"error": {"code": "stale_fence"}}}))
                }
                InputMode::Transport => Err("connection reset".into()),
            },
            _ => Err("unexpected request".into()),
        }
    }
}

#[derive(Default)]
struct PresenterLog {
    presented: Vec<(u64, usize)>,
    held: Option<MirrorFrame>,
    clears: usize,
    closed: bool,
    sink: Option<GestureSink>,
}

/// Stands in for the AppKit window. Like NSImage it retains the displayed
/// frame in memory until cleared; it never copies pixels anywhere.
struct FakePresenter(Rc<RefCell<PresenterLog>>);

impl Presenter for FakePresenter {
    fn present(&mut self, frame: &MirrorFrame) -> Result<(), NativeSurfaceError> {
        let mut log = self.0.borrow_mut();
        if log.closed {
            return Err(NativeSurfaceError::NativeFailure);
        }
        log.presented
            .push((frame.token().sequence, frame.pixels().len()));
        log.held = Some(frame.clone());
        Ok(())
    }
    fn clear(&mut self) {
        let mut log = self.0.borrow_mut();
        log.clears += 1;
        log.held = None;
    }
    fn close(&mut self) {
        let mut log = self.0.borrow_mut();
        log.held = None;
        log.closed = true;
    }
}

struct Rig {
    surface: NativeMirrorSurface<FakeRpc>,
    rpc: Rc<RefCell<RpcState>>,
    window: Rc<RefCell<PresenterLog>>,
}

impl Rig {
    fn new(grant_id: Option<&'static str>) -> Self {
        let rpc = FakeRpc::new(grant_id);
        let state = rpc.0.clone();
        let carrier = MirrorCarrier::open(
            rpc,
            DeviceId::new("device-1").unwrap(),
            SessionId::new("session-1").unwrap(),
        )
        .unwrap();
        let window = Rc::new(RefCell::new(PresenterLog::default()));
        let log = window.clone();
        let surface = NativeMirrorSurface::with_presenter(carrier, move |sink| {
            log.borrow_mut().sink = Some(sink);
            Box::new(FakePresenter(log)) as Box<dyn Presenter>
        });
        Self {
            surface,
            rpc: state,
            window,
        }
    }

    /// What the AppKit view does on mouse-up inside the frame rect.
    fn tap(&self, sequence: u64, x: u32, y: u32, view: (u32, u32)) {
        let sink = self.window.borrow().sink.clone().unwrap();
        sink.tap(sequence, x, y, view);
    }

    /// What the AppKit window delegate does on `windowWillClose:`.
    fn user_closes_window(&self) {
        let sink = self.window.borrow().sink.clone().unwrap();
        sink.window_closed();
    }

    fn pending(&self) -> usize {
        self.surface.queue.state.lock().unwrap().pending.len()
    }

    fn frame_weak(&self) -> Weak<crate::FrameSnapshot> {
        Arc::downgrade(&self.surface.latest.as_ref().unwrap().snapshot)
    }
}

// ------------------------------------------- reachable product path ----

/// The whole product chain over real loopback HTTP: `LoopbackRpc` ->
/// `MirrorCarrier::open` (bridge_open) -> surface `render_next`
/// (`MirrorCarrier::next_frame`) -> window gesture -> surface `pump`
/// (`MirrorCarrier::submit_input`, frame_input). Only the AppKit window is
/// replaced by the in-memory presenter.
#[test]
fn loopback_daemon_chain_open_frame_input_through_surface() {
    let daemon = FakeDaemon::start(Some("grant-1"));
    let carrier = MirrorCarrier::open(
        crate::LoopbackRpc::new(daemon.addr),
        DeviceId::new("device-1").unwrap(),
        SessionId::new("session-1").unwrap(),
    )
    .unwrap();
    let window = Rc::new(RefCell::new(PresenterLog::default()));
    let log = window.clone();
    let mut surface = NativeMirrorSurface::with_presenter(carrier, move |sink| {
        log.borrow_mut().sink = Some(sink);
        Box::new(FakePresenter(log)) as Box<dyn Presenter>
    });
    let sequence = surface.render_next().unwrap();
    assert_eq!(sequence, 7);
    assert_eq!(window.borrow().presented, vec![(7, 3)]);
    let sink = window.borrow().sink.clone().unwrap();
    sink.swipe(sequence, (10, 95), (10, 5), (50, 100));
    let results = surface.pump();
    assert!(matches!(
        results.as_slice(),
        [SurfaceInputResult::Accepted(_)]
    ));
    assert_eq!(daemon.ops(), ["bridge_open", "frame_next", "frame_input"]);
    let input = daemon.last();
    assert_eq!(input["bridge_token"], "bridge-1");
    assert_eq!(input["request"]["frame_sequence"], 7);
    assert_eq!(input["request"]["transform_generation"], 3);
    assert_eq!(
        input["request"]["action"],
        json!({"action": "swipe", "params": {"x1": 20, "y1": 190, "x2": 20, "y2": 10}})
    );
    surface.close();
    assert_eq!(
        surface.render_next(),
        Err(NativeSurfaceError::Invalidated(SurfaceLifecycle::Closed))
    );
    assert_eq!(daemon.ops().len(), 3);
}

// ------------------------------------------------- grant and freshness ----

#[test]
fn first_grantless_gesture_requests_takeover_without_device_input() {
    let mut rig = Rig::new(None);
    let sequence = rig.surface.render_next().unwrap();
    rig.tap(sequence, 10, 10, (100, 200));
    assert_eq!(
        rig.surface.pump(),
        vec![SurfaceInputResult::TakeoverAccepted]
    );
    assert_eq!(rig.rpc.borrow().count("frame_input"), 0);
    assert_eq!(rig.rpc.borrow().count("human_takeover"), 1);
    assert_eq!(rig.surface.displayed_sequence(), None);
    assert_eq!(rig.surface.lifecycle(), SurfaceLifecycle::Open);

    let sequence = rig.surface.render_next().unwrap();
    rig.tap(sequence, 10, 10, (100, 200));
    assert!(matches!(
        rig.surface.pump().as_slice(),
        [SurfaceInputResult::Accepted(_)]
    ));
    assert_eq!(rig.rpc.borrow().count("frame_input"), 1);
}

/// The surface's takeover request must carry a budget larger than the
/// daemon's presence wait, so a human who answers in time is not cut off by
/// the client.
#[test]
fn the_surfaces_takeover_request_uses_the_long_budget() {
    let mut rig = Rig::new(None);
    let sequence = rig.surface.render_next().unwrap();
    rig.tap(sequence, 10, 10, (100, 200));
    assert_eq!(
        rig.surface.pump(),
        vec![SurfaceInputResult::TakeoverAccepted]
    );
    let budgets = rig.rpc.borrow().budgets.clone();
    let takeover_budget = budgets.iter().copied().max().expect("at least one request");
    assert!(
        takeover_budget >= std::time::Duration::from_secs(15),
        "the takeover request must carry a budget larger than the daemon's 12 s presence window: {takeover_budget:?}"
    );
}

#[test]
fn gesture_made_against_an_older_frame_is_refused_not_retargeted() {
    let mut rig = Rig::new(Some("grant-1"));
    let old = rig.surface.render_next().unwrap();
    rig.tap(old, 10, 10, (100, 200));
    let new = rig.surface.render_next().unwrap();
    assert_ne!(old, new);
    assert_eq!(
        rig.surface.pump(),
        vec![SurfaceInputResult::Rejected(NativeSurfaceError::StaleFrame)]
    );
    assert_eq!(rig.rpc.borrow().count("frame_input"), 0);
}

#[test]
fn gesture_without_a_displayed_frame_is_refused() {
    let mut rig = Rig::new(Some("grant-1"));
    rig.tap(7, 10, 10, (100, 200));
    assert_eq!(
        rig.surface.pump(),
        vec![SurfaceInputResult::Rejected(NativeSurfaceError::NoFrame)]
    );
    assert_eq!(rig.rpc.borrow().count("frame_input"), 0);
}

#[test]
fn only_one_gesture_is_forwarded_per_displayed_frame() {
    let mut rig = Rig::new(Some("grant-1"));
    let sequence = rig.surface.render_next().unwrap();
    rig.tap(sequence, 10, 10, (100, 200));
    rig.tap(sequence, 20, 20, (100, 200));
    let results = rig.surface.pump();
    assert!(matches!(results[0], SurfaceInputResult::Accepted(_)));
    assert_eq!(
        results[1],
        SurfaceInputResult::Rejected(NativeSurfaceError::NoFrame)
    );
    assert_eq!(rig.rpc.borrow().count("frame_input"), 1);
    assert_eq!(rig.surface.displayed_sequence(), None);
}

#[test]
fn accepted_gesture_is_device_mapped_and_frame_bound() {
    let mut rig = Rig::new(Some("grant-1"));
    let sequence = rig.surface.render_next().unwrap();
    // A half-size window: view (25, 50) of (50, 100) is device (50, 100).
    rig.tap(sequence, 25, 50, (50, 100));
    assert!(matches!(
        rig.surface.pump().as_slice(),
        [SurfaceInputResult::Accepted(_)]
    ));
    let rpc = rig.rpc.borrow();
    let request = rpc.requests.last().unwrap();
    assert_eq!(request["op"], "frame_input");
    assert_eq!(request["request"]["frame_sequence"], sequence);
    assert_eq!(request["request"]["credit_generation"], 2);
    assert_eq!(request["request"]["transform_generation"], 3);
    assert_eq!(request["request"]["grant_id"], "grant-1");
    assert_eq!(request["binding"]["fence_epoch"], 9);
    assert_eq!(
        request["request"]["action"],
        json!({"action": "tap", "params": {"x": 50, "y": 100}})
    );
}

// ----------------------------------------------------------- lifecycle ----

fn assert_fully_invalidated(
    mut rig: Rig,
    expected: SurfaceLifecycle,
    weak: Weak<crate::FrameSnapshot>,
) {
    let requests_before = rig.rpc.borrow().requests.len();
    assert_eq!(rig.surface.lifecycle(), expected);
    assert_eq!(rig.surface.displayed_sequence(), None);
    assert!(rig.surface.carrier().is_revoked());
    assert_eq!(rig.pending(), 0);
    {
        let window = rig.window.borrow();
        assert!(window.closed);
        assert!(window.held.is_none());
        assert!(window.clears >= 1);
    }
    // Frame bytes are released by the surface, carrier and window alike.
    assert!(weak.upgrade().is_none(), "frame bytes still retained");
    // The queue is sealed: a late window gesture cannot be accepted.
    rig.tap(7, 1, 1, (100, 200));
    assert_eq!(rig.pending(), 0);
    assert!(rig.surface.pump().is_empty());
    assert_eq!(
        rig.surface.render_next(),
        Err(NativeSurfaceError::Invalidated(expected))
    );
    // Nothing reached the daemon after invalidation.
    assert_eq!(rig.rpc.borrow().requests.len(), requests_before);
}

fn rig_with_frame_and_pending_gesture() -> (Rig, Weak<crate::FrameSnapshot>) {
    let mut rig = Rig::new(Some("grant-1"));
    let sequence = rig.surface.render_next().unwrap();
    rig.tap(sequence, 10, 10, (100, 200));
    assert_eq!(rig.pending(), 1);
    let weak = rig.frame_weak();
    (rig, weak)
}

#[test]
fn explicit_close_clears_frame_and_stops_input() {
    let (mut rig, weak) = rig_with_frame_and_pending_gesture();
    rig.surface.close();
    assert_fully_invalidated(rig, SurfaceLifecycle::Closed, weak);
}

#[test]
fn user_closing_the_window_clears_frame_and_stops_input() {
    let (mut rig, weak) = rig_with_frame_and_pending_gesture();
    rig.user_closes_window();
    assert!(rig.surface.pump().is_empty());
    assert_fully_invalidated(rig, SurfaceLifecycle::Closed, weak);
}

#[test]
fn device_or_session_switch_clears_frame_and_stops_input() {
    let (mut rig, weak) = rig_with_frame_and_pending_gesture();
    rig.surface.session_changed();
    assert_fully_invalidated(rig, SurfaceLifecycle::SessionChanged, weak);
}

#[test]
fn disconnect_clears_frame_and_stops_input() {
    let (mut rig, weak) = rig_with_frame_and_pending_gesture();
    rig.surface.disconnected();
    assert_fully_invalidated(rig, SurfaceLifecycle::Disconnected, weak);
}

#[test]
fn human_takeover_clears_frame_and_stops_input() {
    let (mut rig, weak) = rig_with_frame_and_pending_gesture();
    rig.surface.human_takeover();
    assert_fully_invalidated(rig, SurfaceLifecycle::HumanTakeover, weak);
}

#[test]
fn first_terminal_reason_is_kept() {
    let (mut rig, weak) = rig_with_frame_and_pending_gesture();
    rig.surface.human_takeover();
    rig.surface.close();
    assert_fully_invalidated(rig, SurfaceLifecycle::HumanTakeover, weak);
}

#[test]
fn transport_failure_on_frame_pull_is_a_disconnect() {
    let (mut rig, weak) = rig_with_frame_and_pending_gesture();
    rig.rpc.borrow_mut().frame_mode = FrameMode::Transport;
    assert!(matches!(
        rig.surface.render_next(),
        Err(NativeSurfaceError::Mirror(MirrorError::Transport(_)))
    ));
    assert_fully_invalidated(rig, SurfaceLifecycle::Disconnected, weak);
}

#[test]
fn frame_for_another_session_is_a_session_change() {
    let (mut rig, weak) = rig_with_frame_and_pending_gesture();
    rig.rpc.borrow_mut().frame_mode = FrameMode::ForeignSession;
    assert_eq!(
        rig.surface.render_next(),
        Err(NativeSurfaceError::Mirror(MirrorError::StaleSession))
    );
    assert_fully_invalidated(rig, SurfaceLifecycle::SessionChanged, weak);
}

#[test]
fn daemon_fence_refusal_on_input_fences_the_surface() {
    let (mut rig, weak) = rig_with_frame_and_pending_gesture();
    rig.rpc.borrow_mut().input_mode = InputMode::StaleFence;
    assert_eq!(
        rig.surface.pump(),
        vec![SurfaceInputResult::Rejected(NativeSurfaceError::Mirror(
            MirrorError::Remote("stale_fence".into())
        ))]
    );
    assert_eq!(rig.rpc.borrow().count("frame_input"), 1);
    assert_fully_invalidated(rig, SurfaceLifecycle::Fenced, weak);
}

#[test]
fn unknown_input_outcome_disconnects_and_refuses_the_rest_of_the_batch() {
    let mut rig = Rig::new(Some("grant-1"));
    let sequence = rig.surface.render_next().unwrap();
    rig.tap(sequence, 10, 10, (100, 200));
    rig.tap(sequence, 11, 11, (100, 200));
    let weak = rig.frame_weak();
    rig.rpc.borrow_mut().input_mode = InputMode::Transport;
    let results = rig.surface.pump();
    assert!(matches!(
        results[0],
        SurfaceInputResult::Rejected(NativeSurfaceError::Mirror(MirrorError::Transport(_)))
    ));
    assert_eq!(
        results[1],
        SurfaceInputResult::Rejected(NativeSurfaceError::Invalidated(
            SurfaceLifecycle::Disconnected
        ))
    );
    assert_eq!(rig.rpc.borrow().count("frame_input"), 1);
    assert_fully_invalidated(rig, SurfaceLifecycle::Disconnected, weak);
}

#[test]
fn dropping_the_surface_releases_frame_bytes_and_closes_the_window() {
    let (rig, weak) = rig_with_frame_and_pending_gesture();
    let window = rig.window.clone();
    drop(rig);
    assert!(weak.upgrade().is_none());
    assert!(window.borrow().closed);
}

#[test]
fn gesture_queue_is_bounded() {
    let mut rig = Rig::new(Some("grant-1"));
    let sequence = rig.surface.render_next().unwrap();
    for _ in 0..(MAX_PENDING_INPUTS + 8) {
        rig.tap(sequence, 1, 1, (100, 200));
    }
    assert_eq!(rig.pending(), MAX_PENDING_INPUTS);
    assert_eq!(rig.surface.queue.state.lock().unwrap().overflowed, 8);
}

// ------------------------------------------------- coordinate mapping ----

fn transform(
    rotation: ScreenRotation,
    device: (u32, u32),
    viewport: (u32, u32),
    offset: (i32, i32),
) -> DisplayTransform {
    DisplayTransform {
        generation: TransformGeneration::new(1),
        rotation,
        device_width: device.0,
        device_height: device.1,
        viewport_width: viewport.0,
        viewport_height: viewport.1,
        offset_x: offset.0,
        offset_y: offset.1,
    }
}

fn portrait() -> DisplayTransform {
    transform(ScreenRotation::Degrees0, (100, 200), (100, 200), (0, 0))
}

fn tap(x: u32, y: u32, view: (u32, u32)) -> Gesture {
    Gesture {
        frame_sequence: 1,
        action: GestureAction::Tap { x, y },
        view_width: view.0,
        view_height: view.1,
    }
}

const OUTSIDE: Result<MirrorInput, NativeSurfaceError> =
    Err(NativeSurfaceError::InputOutsideViewport);

#[test]
fn mapping_identity_corners_are_inclusive_and_edges_exclusive() {
    let t = portrait();
    assert_eq!(
        map_gesture(&tap(0, 0, (100, 200)), &t),
        Ok(MirrorInput::Tap { x: 0, y: 0 })
    );
    assert_eq!(
        map_gesture(&tap(99, 199, (100, 200)), &t),
        Ok(MirrorInput::Tap { x: 99, y: 199 })
    );
    assert_eq!(map_gesture(&tap(100, 0, (100, 200)), &t), OUTSIDE);
    assert_eq!(map_gesture(&tap(0, 200, (100, 200)), &t), OUTSIDE);
}

#[test]
fn mapping_scales_window_points_into_device_pixels() {
    let t = portrait();
    // Smaller window: last view pixel lands inside the last device pixels.
    assert_eq!(
        map_gesture(&tap(49, 99, (50, 100)), &t),
        Ok(MirrorInput::Tap { x: 98, y: 198 })
    );
    // Larger (Retina-like) window: floor scaling never exceeds the device.
    assert_eq!(
        map_gesture(&tap(299, 599, (300, 600)), &t),
        Ok(MirrorInput::Tap { x: 99, y: 199 })
    );
    assert_eq!(map_gesture(&tap(300, 0, (300, 600)), &t), OUTSIDE);
}

#[test]
fn mapping_rejects_degenerate_and_extreme_inputs_without_panicking() {
    let t = portrait();
    assert_eq!(map_gesture(&tap(0, 0, (0, 200)), &t), OUTSIDE);
    assert_eq!(map_gesture(&tap(0, 0, (100, 0)), &t), OUTSIDE);
    assert_eq!(
        map_gesture(&tap(u32::MAX - 1, u32::MAX - 1, (u32::MAX, u32::MAX)), &t),
        Ok(MirrorInput::Tap { x: 99, y: 199 })
    );
    assert_eq!(
        map_gesture(&tap(u32::MAX, 0, (u32::MAX, u32::MAX)), &t),
        OUTSIDE
    );
    assert_eq!(map_gesture(&tap(u32::MAX, 0, (u32::MAX, 1)), &t), OUTSIDE);
    let zero = transform(ScreenRotation::Degrees0, (0, 200), (100, 200), (0, 0));
    assert_eq!(map_gesture(&tap(0, 0, (100, 200)), &zero), OUTSIDE);
}

#[test]
fn mapping_applies_offset_and_rejects_points_pushed_off_device() {
    let t = transform(ScreenRotation::Degrees0, (100, 200), (100, 100), (0, 50));
    assert_eq!(
        map_gesture(&tap(0, 0, (100, 100)), &t),
        Ok(MirrorInput::Tap { x: 0, y: 50 })
    );
    let pushed = transform(ScreenRotation::Degrees0, (100, 200), (100, 200), (1, 0));
    assert_eq!(map_gesture(&tap(99, 0, (100, 200)), &pushed), OUTSIDE);
    let negative = transform(ScreenRotation::Degrees0, (100, 200), (100, 200), (-1, 0));
    assert_eq!(map_gesture(&tap(0, 0, (100, 200)), &negative), OUTSIDE);
    assert_eq!(
        map_gesture(&tap(1, 0, (100, 200)), &negative),
        Ok(MirrorInput::Tap { x: 0, y: 0 })
    );
}

#[test]
fn mapping_rotations_send_presentation_corners_to_device_corners() {
    let view_landscape = (200, 100);
    let r90 = transform(ScreenRotation::Degrees90, (100, 200), (200, 100), (0, 0));
    assert_eq!(
        map_gesture(&tap(0, 0, view_landscape), &r90),
        Ok(MirrorInput::Tap { x: 99, y: 0 })
    );
    assert_eq!(
        map_gesture(&tap(199, 99, view_landscape), &r90),
        Ok(MirrorInput::Tap { x: 0, y: 199 })
    );
    let r270 = transform(ScreenRotation::Degrees270, (100, 200), (200, 100), (0, 0));
    assert_eq!(
        map_gesture(&tap(0, 0, view_landscape), &r270),
        Ok(MirrorInput::Tap { x: 0, y: 199 })
    );
    assert_eq!(
        map_gesture(&tap(199, 99, view_landscape), &r270),
        Ok(MirrorInput::Tap { x: 99, y: 0 })
    );
    let r180 = transform(ScreenRotation::Degrees180, (100, 200), (100, 200), (0, 0));
    assert_eq!(
        map_gesture(&tap(0, 0, (100, 200)), &r180),
        Ok(MirrorInput::Tap { x: 99, y: 199 })
    );
    assert_eq!(
        map_gesture(&tap(99, 199, (100, 200)), &r180),
        Ok(MirrorInput::Tap { x: 0, y: 0 })
    );
    // A portrait viewport claimed as rotated overflows the device and fails.
    let wrong = transform(ScreenRotation::Degrees90, (100, 200), (100, 200), (0, 0));
    assert_eq!(map_gesture(&tap(0, 199, (100, 200)), &wrong), OUTSIDE);
}

#[test]
fn swipe_with_any_endpoint_outside_is_refused_whole() {
    let t = portrait();
    let inside = Gesture {
        frame_sequence: 1,
        action: GestureAction::Swipe {
            x1: 0,
            y1: 0,
            x2: 99,
            y2: 199,
        },
        view_width: 100,
        view_height: 200,
    };
    assert_eq!(
        map_gesture(&inside, &t),
        Ok(MirrorInput::Swipe {
            x1: 0,
            y1: 0,
            x2: 99,
            y2: 199
        })
    );
    let outside = Gesture {
        action: GestureAction::Swipe {
            x1: 0,
            y1: 0,
            x2: 100,
            y2: 199,
        },
        ..inside
    };
    assert_eq!(map_gesture(&outside, &t), OUTSIDE);
}

// ------------------------------------------ source-level safety checks ----

/// Every production source, including the host binary.
const PRODUCTION_SOURCES: [(&str, &str); 6] = [
    ("src/lib.rs", include_str!("../lib.rs")),
    (
        "src/native_surface.rs",
        include_str!("../native_surface.rs"),
    ),
    ("src/native_surface.m", include_str!("../native_surface.m")),
    (
        "src/bin/mgo-mirror-window.rs",
        include_str!("../bin/mgo-mirror-window.rs"),
    ),
    ("build.rs", include_str!("../../build.rs")),
    ("Cargo.toml", include_str!("../../Cargo.toml")),
];

/// Library sources never log at all; the binary prints fixed status lines.
const LIBRARY_SOURCES: [(&str, &str); 3] = [
    ("src/lib.rs", include_str!("../lib.rs")),
    (
        "src/native_surface.rs",
        include_str!("../native_surface.rs"),
    ),
    ("src/native_surface.m", include_str!("../native_surface.m")),
];

fn assert_absent(tokens: &[&str]) {
    assert_absent_in(&PRODUCTION_SOURCES, tokens);
}

fn assert_absent_in(sources: &[(&str, &str)], tokens: &[&str]) {
    for (path, source) in sources {
        for token in tokens {
            assert!(
                !source.contains(token),
                "{path} contains forbidden `{token}`"
            );
        }
    }
}

#[test]
fn no_host_pointer_or_keyboard_automation_is_used() {
    assert_absent(&[
        // Quartz event synthesis, cursor warping and global event taps.
        "CGEventPost",
        "CGEventCreate",
        "CGEventTap",
        "CGEventSource",
        "CGWarpMouseCursorPosition",
        "CGAssociateMouseAndMouseCursorPosition",
        "CGDisplayMoveCursor",
        "IOHIDPost",
        "IOHIDSetCursor",
        // Accessibility and scripting control of other apps.
        "AXUIElement",
        "AXIsProcessTrusted",
        "NSAppleScript",
        "osascript",
        "NSAppleEventDescriptor",
        "System Events",
        // Host-wide input observation.
        "addGlobalMonitorForEvents",
        "NSEvent.mouseLocation",
        "[NSEvent mouseLocation]",
        // Rust host-input automation crates.
        "enigo",
        "rdev",
        "autopilot",
        "device_query",
    ]);
    // The only input source is the mirror view's own mouse handlers using
    // window-local coordinates. No keyboard handler forwards keystrokes.
    let objc = include_str!("../native_surface.m");
    assert!(objc.contains("- (void)mouseDown:(NSEvent *)event"));
    assert!(objc.contains("- (void)mouseUp:(NSEvent *)event"));
    assert!(objc.contains("convertPoint:event.locationInWindow fromView:nil"));
    assert!(!objc.contains("keyDown:"));
    assert!(!objc.contains("keyUp:"));
    // The single `sendEvent:` dispatches events already queued for this
    // process by the window server; nothing is synthesized or posted.
    assert_eq!(objc.matches("sendEvent:").count(), 1);
    assert!(objc.contains("[NSApp nextEventMatchingMask:NSEventMaskAny"));
    assert!(!objc.contains("postEvent:"));
}

#[test]
fn frame_bytes_have_no_persistence_path() {
    assert_absent(&[
        "std::fs",
        "fs::write",
        "File::create",
        "File::open",
        "OpenOptions",
        "tempfile",
        "writeToFile",
        "writeToURL",
        "createFileAtPath",
        "NSFileManager",
        "NSFileHandle",
        "NSUserDefaults",
        "NSKeyedArchiver",
        "NSPasteboard",
        "CGImageDestination",
        "fopen",
        "fwrite",
        "dbg!",
    ]);
    assert_absent_in(
        &LIBRARY_SOURCES,
        &["println!", "eprintln!", "print!", "NSLog", "printf"],
    );
    // The native side copies bytes into in-memory NSData only.
    let objc = include_str!("../native_surface.m");
    assert!(objc.contains("[NSData dataWithBytes:bytes length:length]"));
}
