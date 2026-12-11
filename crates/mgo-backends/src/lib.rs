pub mod android;
pub mod android_protocol;
pub mod harmonyos;
pub mod ios;
pub mod ios_runner_supervisor;
pub mod linux;
pub mod macos;
pub mod mobile_self;
pub mod mock;
pub mod remote_peer;
pub mod windows;

pub use android::{
    AndroidBackend, discover_adb_binary, discover_ffmpeg_binary, discover_scrcpy_server_jar,
};
pub use harmonyos::{
    HarmonyFormFactor, HarmonyOsBackend, discover_hdc_binary, parse_harmony_form_factor,
};
pub use ios::IosBackend;
pub use linux::LinuxDesktopBackend;
pub use macos::{MacosDesktopBackend, macos_accessibility_trusted, macos_display_size};
pub use mobile_self::{
    ANDROID_SELF_ABSTRACT_SOCKET, AndroidSelfBackend, DEFAULT_ANDROID_SELF_PORT,
    DEFAULT_HARMONY_SELF_PORT, DEFAULT_IOS_SELF_PORT, HarmonySelfBackend, IosSelfBackend,
    MAX_MOBILE_BRIDGE_LINE_BYTES, MobileBridgeRequest, MobileBridgeResponse, MobileSelfBackend,
};
pub use mock::MockBackend;
pub use remote_peer::{
    PEER_ACTION_AAD, PEER_ACTION_RESP_AAD, PEER_AUDIT_AAD, PEER_OBSERVE_AAD, RemotePeerBackend,
};
pub use windows::WindowsDesktopBackend;

use mgo_core::{CompositeBackend, ControlBackend, PeerRegistry};
use std::sync::Arc;

/// Builds the unified live backend graph covering all 6 platforms, Direction C mobile-self,
/// and Direction D / cross-device paired remote peers under ONE `CompositeBackend`.
pub fn build_live_backends(node_id: &str, peers: Arc<PeerRegistry>) -> CompositeBackend {
    let backends: Vec<Arc<dyn ControlBackend>> = vec![
        Arc::new(AndroidBackend::new(node_id)),
        Arc::new(IosBackend::new(node_id)),
        Arc::new(HarmonyOsBackend::new(node_id)),
        Arc::new(MacosDesktopBackend::new(node_id)),
        Arc::new(WindowsDesktopBackend::new(node_id)),
        Arc::new(LinuxDesktopBackend::new(node_id)),
        Arc::new(MobileSelfBackend::for_current_runtime(node_id)),
        Arc::new(RemotePeerBackend::new(node_id, peers)),
    ];
    CompositeBackend::new(backends)
}

/// Builds the explicit `--mock` backend graph (Mock devices + Paired Remote Peer).
/// Never used unless `--mock` is explicitly passed.
pub fn build_mock_backends(node_id: &str, peers: Arc<PeerRegistry>) -> CompositeBackend {
    build_mock_backends_with_count(node_id, peers, 2)
}

pub fn build_mock_backends_with_count(
    node_id: &str,
    peers: Arc<PeerRegistry>,
    mock_devices: usize,
) -> CompositeBackend {
    let backends: Vec<Arc<dyn ControlBackend>> = vec![
        Arc::new(MockBackend::with_device_count(node_id, mock_devices)),
        Arc::new(RemotePeerBackend::new(node_id, peers)),
    ];
    CompositeBackend::new(backends)
}
