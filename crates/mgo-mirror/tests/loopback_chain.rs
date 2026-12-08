//! Public-API chain used by the `mgo-mirror-window` binary, over a synthetic
//! loopback daemon: open -> frame -> input, plus local revocation.

#[path = "support/fake_daemon.rs"]
mod fake_daemon;

use fake_daemon::{DelayedDaemon, FakeDaemon};
use mgo_core::phase1::identity::{DeviceId, SessionId};
use mgo_mirror::{LoopbackRpc, MirrorCarrier, MirrorError, MirrorInput};
use std::time::Duration;

fn open(daemon: &FakeDaemon) -> MirrorCarrier<LoopbackRpc> {
    MirrorCarrier::open(
        LoopbackRpc::new(daemon.addr),
        DeviceId::new("device-1").unwrap(),
        SessionId::new("session-1").unwrap(),
    )
    .unwrap()
}

#[test]
fn public_carrier_chain_reaches_the_daemon_over_loopback() {
    let daemon = FakeDaemon::start(Some("grant-1"));
    let mut carrier = open(&daemon);
    assert_eq!(
        carrier.binding().grant_id.as_ref().map(|id| id.as_str()),
        Some("grant-1")
    );
    let frame = carrier.next_frame().unwrap();
    assert_eq!(frame.token().sequence, 7);
    assert_eq!(frame.pixels(), b"mgo");
    let result = carrier
        .submit_input(&frame, MirrorInput::Tap { x: 5, y: 6 })
        .unwrap();
    assert_eq!(result.fence_epoch.get(), 9);
    assert_eq!(daemon.ops(), ["bridge_open", "frame_next", "frame_input"]);
    assert_eq!(daemon.last()["request"]["frame_sequence"], 7);
}

#[test]
fn grantless_binding_never_sends_frame_input() {
    let daemon = FakeDaemon::start(None);
    let mut carrier = open(&daemon);
    let frame = carrier.next_frame().unwrap();
    assert_eq!(
        carrier.submit_input(&frame, MirrorInput::Tap { x: 5, y: 6 }),
        Err(MirrorError::HumanActionNotAuthorized)
    );
    assert_eq!(daemon.ops(), ["bridge_open", "frame_next"]);
}

#[test]
fn revoked_carrier_makes_no_further_daemon_calls() {
    let daemon = FakeDaemon::start(Some("grant-1"));
    let mut carrier = open(&daemon);
    let frame = carrier.next_frame().unwrap();
    carrier.revoke();
    assert_eq!(
        carrier.submit_input(&frame, MirrorInput::Tap { x: 5, y: 6 }),
        Err(MirrorError::Revoked)
    );
    assert!(matches!(carrier.next_frame(), Err(MirrorError::Revoked)));
    assert_eq!(carrier.refresh_binding(), Err(MirrorError::Revoked));
    assert_eq!(daemon.ops(), ["bridge_open", "frame_next"]);
}

/// The takeover request must survive a daemon that is slower than the ordinary
/// request budget.
///
/// The daemon waits up to 8 s for the operating system's biometric confirmation
/// and the takeover presence window is 12 s. A client that gives up after 5 s
/// would time out while the daemon is still legitimately waiting for the
/// human, so an accepted human gesture would look like "nothing happened"
/// while the daemon had already issued the grant.
///
/// This runs over the real product transport (`LoopbackRpc`), not a fake RPC
/// trait, so it proves the client budget itself covers the delay.
#[test]
fn takeover_survives_a_daemon_slower_than_the_ordinary_request_budget() {
    // 6 s is longer than the ordinary 5 s budget and shorter than the 15 s
    // takeover budget.
    let daemon = DelayedDaemon::start(Duration::from_secs(6));
    let mut carrier = MirrorCarrier::open(
        LoopbackRpc::new(daemon.addr),
        DeviceId::new("device-1").unwrap(),
        SessionId::new("session-1").unwrap(),
    )
    .unwrap();
    carrier.request_takeover().unwrap();
    assert_eq!(
        carrier.binding().grant_id.as_ref().map(|id| id.as_str()),
        Some("grant-1")
    );
}
