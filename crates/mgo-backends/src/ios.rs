use async_trait::async_trait;
use mgo_core::{
    Action, ActionExecResult, BackendError, ConnectionState, ControlBackend, DeviceCapabilities,
    DeviceDescriptor, HumanInputEvent, LatencyStats, Platform, RgbaFrame, StreamHandle, TargetKind,
    UiNode,
};
use serde::Deserialize;
#[cfg(target_os = "macos")]
use tokio::process::Command;

#[derive(Debug, Deserialize)]
struct XcDeviceEntry {
    identifier: String,
    name: Option<String>,
    platform: Option<String>,
    available: Option<bool>,
    simulator: Option<bool>,
}

/// Honest fail-closed iOS backend:
/// - macOS: read-only `xcrun xcdevice list` discovery distinguishing physical iOS devices
///   (iPhone Mirroring lane vs Developer/XCUITest/CoreDevice lane).
/// - Never fakes control or claims unverified mutation support; fails closed with clear reason.
pub struct IosBackend {
    node_id: String,
}

impl IosBackend {
    pub fn new(node_id: impl Into<String>) -> Self {
        Self {
            node_id: node_id.into(),
        }
    }

    pub fn parse_xcdevice_json(raw: &str, node_id: &str) -> Vec<DeviceDescriptor> {
        let Ok(entries) = serde_json::from_str::<Vec<XcDeviceEntry>>(raw) else {
            return Vec::new();
        };
        entries
            .into_iter()
            .filter(|e| {
                !e.simulator.unwrap_or(false)
                    && e.platform
                        .as_deref()
                        .unwrap_or("")
                        .to_ascii_lowercase()
                        .contains("iphoneos")
            })
            .map(|e| {
                let avail = e.available.unwrap_or(false);
                DeviceDescriptor {
                    id: format!("ios:{}", e.identifier),
                    name: e.name.unwrap_or_else(|| e.identifier.clone()),
                    platform: Platform::Ios,
                    target_kind: TargetKind::AttachedPhone,
                    state: if avail {
                        ConnectionState::Unavailable
                    } else {
                        ConnectionState::Offline
                    },
                    is_mock: false,
                    width: 0,
                    height: 0,
                    node_id: node_id.to_string(),
                    remote_peer_id: None,
                    capabilities: DeviceCapabilities {
                        video_stream: false,
                        screenshot_rgba: false,
                        ui_tree: false,
                        touch: false,
                        pointer: false,
                        keyboard: false,
                        text_input: false,
                        launch_app: false,
                        clipboard_readback: false,
                        human_preemption: true,
                    },
                    detail: Some(
                        "discovered via xcdevice (read-only); Developer/XCUITest/CoreDevice & iPhone Mirroring lanes unverified (fail-closed)".to_string(),
                    ),
                }
            })
            .collect()
    }
}

#[async_trait]
impl ControlBackend for IosBackend {
    fn name(&self) -> &'static str {
        "ios"
    }

    async fn discover(&self) -> Vec<DeviceDescriptor> {
        #[cfg(target_os = "macos")]
        {
            let Ok(out) = Command::new("xcrun")
                .args(["xcdevice", "list", "--timeout", "1"])
                .output()
                .await
            else {
                return Vec::new();
            };
            if !out.status.success() {
                return Vec::new();
            }
            Self::parse_xcdevice_json(&String::from_utf8_lossy(&out.stdout), &self.node_id)
        }
        #[cfg(not(target_os = "macos"))]
        {
            let _ = &self.node_id;
            Vec::new()
        }
    }

    async fn start_stream(&self, device_id: &str) -> Result<StreamHandle, BackendError> {
        Err(BackendError::Unavailable(format!(
            "iOS live video stream for {device_id} is unverified and fails closed (requires Developer/CoreDevice or verified macOS iPhone Mirroring lane)"
        )))
    }

    async fn stop_stream(&self, _device_id: &str) -> Result<(), BackendError> {
        Ok(())
    }

    async fn latest_rgba(&self, device_id: &str) -> Result<RgbaFrame, BackendError> {
        Err(BackendError::Unavailable(format!(
            "iOS screenshot capture for {device_id} fails closed until Developer/XCUITest lane is configured"
        )))
    }

    async fn ui_tree(&self, device_id: &str) -> Result<Vec<UiNode>, BackendError> {
        Err(BackendError::Unavailable(format!(
            "iOS UI tree for {device_id} fails closed until XCUITest agent is attached"
        )))
    }

    async fn inject_human_input(
        &self,
        device_id: &str,
        _event: &HumanInputEvent,
    ) -> Result<(), BackendError> {
        Err(BackendError::Unavailable(format!(
            "iOS input injection for {device_id} is fail-closed (unverified)"
        )))
    }

    async fn execute_action(
        &self,
        device_id: &str,
        _action: &Action,
        _simulate_unknown: bool,
    ) -> Result<ActionExecResult, BackendError> {
        Err(BackendError::Unavailable(format!(
            "iOS control action for {device_id} is fail-closed (unverified)"
        )))
    }

    async fn latency_stats(&self, _device_id: &str) -> LatencyStats {
        LatencyStats::default()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn xcdevice_parser_filters_physical_ios_and_marks_fail_closed() {
        let json = r#"[
            {"identifier":"SIM-1","name":"iPhone 16","platform":"com.apple.platform.iphonesimulator","available":true,"simulator":true},
            {"identifier":"00008130-ABCD","name":"Owner iPhone","platform":"com.apple.platform.iphoneos","available":true,"simulator":false}
        ]"#;
        let devs = IosBackend::parse_xcdevice_json(json, "node-mac");
        assert_eq!(devs.len(), 1);
        assert_eq!(devs[0].id, "ios:00008130-ABCD");
        assert_eq!(devs[0].state, ConnectionState::Unavailable);
        assert!(!devs[0].capabilities.touch);
    }
}
