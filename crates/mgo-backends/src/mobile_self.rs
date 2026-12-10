use async_trait::async_trait;
use mgo_core::{
    Action, ActionExecResult, BackendError, ConnectionState, ControlBackend, DeviceCapabilities,
    DeviceDescriptor, HumanInputEvent, LatencyStats, Platform, RgbaFrame, StreamHandle, TargetKind,
    UiNode,
};

/// Direction C (Phone -> Self) unified on-device runtime contract sharing `ControlBackend`:
/// - Android on-device: `app_process` uid 2000 / AccessibilityService bridge contract
/// - HarmonyOS on-device: `uitest` / Accessibility extension contract
/// - iOS on-device: honest sandboxed fail-closed boundary (no background cross-app touch injection)
pub struct MobileSelfBackend {
    node_id: String,
    platform: Option<Platform>,
}

impl MobileSelfBackend {
    pub fn for_current_runtime(node_id: impl Into<String>) -> Self {
        let platform = if cfg!(target_os = "android") {
            Some(Platform::Android)
        } else if cfg!(target_os = "ios") {
            Some(Platform::Ios)
        } else {
            None
        };
        Self {
            node_id: node_id.into(),
            platform,
        }
    }

    /// Explicit contract descriptor for a mobile platform (used by matrix & conformance tests).
    pub fn descriptor_for(platform: Platform, node_id: &str) -> DeviceDescriptor {
        match platform {
            Platform::Android => DeviceDescriptor {
                id: "mobile-self:android".to_string(),
                name: "Android On-Device Self Runtime".to_string(),
                platform: Platform::Android,
                target_kind: TargetKind::LocalMobile,
                state: ConnectionState::Unavailable,
                is_mock: false,
                width: 0,
                height: 0,
                node_id: node_id.to_string(),
                remote_peer_id: None,
                capabilities: DeviceCapabilities {
                    video_stream: false,
                    screenshot_rgba: true,
                    ui_tree: true,
                    touch: true,
                    pointer: false,
                    keyboard: true,
                    text_input: true,
                    launch_app: true,
                    clipboard_readback: false,
                    human_preemption: true,
                },
                detail: Some(
                    "Direction C contract: requires on-device Android AccessibilityService or app_process uid 2000 bridge (unverified)".into(),
                ),
            },
            Platform::HarmonyOs => DeviceDescriptor {
                id: "mobile-self:harmonyos".to_string(),
                name: "HarmonyOS On-Device Self Runtime".to_string(),
                platform: Platform::HarmonyOs,
                target_kind: TargetKind::LocalMobile,
                state: ConnectionState::Unavailable,
                is_mock: false,
                width: 0,
                height: 0,
                node_id: node_id.to_string(),
                remote_peer_id: None,
                capabilities: DeviceCapabilities {
                    human_preemption: true,
                    ..Default::default()
                },
                detail: Some(
                    "Direction C contract: requires HarmonyOS Accessibility/uitest bridge (fail-closed, unverified)".into(),
                ),
            },
            _ => DeviceDescriptor {
                id: "mobile-self:ios".to_string(),
                name: "iOS On-Device Self Runtime".to_string(),
                platform: Platform::Ios,
                target_kind: TargetKind::LocalMobile,
                state: ConnectionState::Unavailable,
                is_mock: false,
                width: 0,
                height: 0,
                node_id: node_id.to_string(),
                remote_peer_id: None,
                capabilities: DeviceCapabilities {
                    human_preemption: true,
                    ..Default::default()
                },
                detail: Some(
                    "Direction C iOS boundary: iOS App Sandbox prohibits cross-app touch injection (fail-closed)".into(),
                ),
            },
        }
    }
}

#[async_trait]
impl ControlBackend for MobileSelfBackend {
    fn name(&self) -> &'static str {
        "mobile-self"
    }

    async fn discover(&self) -> Vec<DeviceDescriptor> {
        match self.platform {
            Some(p) => vec![Self::descriptor_for(p, &self.node_id)],
            None => Vec::new(),
        }
    }

    async fn start_stream(&self, device_id: &str) -> Result<StreamHandle, BackendError> {
        Err(BackendError::Unavailable(format!(
            "mobile-self stream for {device_id} requires on-device runtime bridge"
        )))
    }

    async fn stop_stream(&self, _device_id: &str) -> Result<(), BackendError> {
        Ok(())
    }

    async fn latest_rgba(&self, device_id: &str) -> Result<RgbaFrame, BackendError> {
        Err(BackendError::Unavailable(format!(
            "mobile-self RGBA capture for {device_id} requires on-device bridge (fail-closed)"
        )))
    }

    async fn ui_tree(&self, device_id: &str) -> Result<Vec<UiNode>, BackendError> {
        Err(BackendError::Unavailable(format!(
            "mobile-self UI tree for {device_id} requires AccessibilityService bridge (fail-closed)"
        )))
    }

    async fn inject_human_input(
        &self,
        device_id: &str,
        _event: &HumanInputEvent,
    ) -> Result<(), BackendError> {
        Err(BackendError::Unavailable(format!(
            "mobile-self input for {device_id} is fail-closed without active on-device bridge"
        )))
    }

    async fn execute_action(
        &self,
        device_id: &str,
        _action: &Action,
        _simulate_unknown: bool,
    ) -> Result<ActionExecResult, BackendError> {
        Err(BackendError::Unavailable(format!(
            "mobile-self action for {device_id} is fail-closed without active on-device bridge"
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
    fn ios_mobile_self_is_strictly_fail_closed() {
        let d = MobileSelfBackend::descriptor_for(Platform::Ios, "node-ios");
        assert_eq!(d.target_kind, TargetKind::LocalMobile);
        assert_eq!(d.state, ConnectionState::Unavailable);
        assert!(!d.capabilities.touch);
    }
}
