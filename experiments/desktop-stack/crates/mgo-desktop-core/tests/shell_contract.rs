//! Contract tests for the shared desktop shell seam.
//!
//! Both candidate shells (Tauri and Slint) derive their UI from the same
//! `DesktopSnapshot`. These tests pin the shape of that seam so a change to
//! one shell's data contract cannot silently drift from the other.

use mgo_desktop_core::{DesktopSnapshot, DesktopTransport, MockTransport};

#[test]
fn snapshot_serializes_to_the_same_wire_shape_for_both_shells() {
    let snapshot = MockTransport::default().snapshot();
    let json = serde_json::to_string(&snapshot).expect("snapshot serializes");
    let parsed: serde_json::Value = serde_json::from_str(&json).expect("snapshot parses");

    assert_eq!(parsed["connection_status"], "Mock transport · not connected to a device");
    assert_eq!(
        parsed["mirror_status"],
        "Mirror preview placeholder — no video or device mirroring"
    );
    assert_eq!(parsed["selected_device_id"], "phone-01");
    assert_eq!(parsed["devices"].as_array().expect("device array").len(), 3);
    assert_eq!(parsed["devices"][0]["platform"], "iOS · mock");
}

#[test]
fn snapshot_round_trips_without_loss() {
    let snapshot = MockTransport::default().snapshot();
    let encoded = serde_json::to_vec(&snapshot).expect("snapshot encodes");
    let decoded: DesktopSnapshot = serde_json::from_slice(&encoded).expect("snapshot decodes");
    assert_eq!(snapshot, decoded);
}

#[test]
fn selecting_a_known_device_updates_only_the_selection() {
    let mut transport = MockTransport::default();
    let before = transport.snapshot();
    let after = transport.select_device("phone-02").expect("known device selects");

    assert_eq!(after.selected_device_id.as_deref(), Some("phone-02"));
    assert_eq!(after.devices, before.devices);
    assert_eq!(after.connection_status, before.connection_status);
    assert_eq!(after.mirror_status, before.mirror_status);
}
