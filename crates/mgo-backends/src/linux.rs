use async_trait::async_trait;
use mgo_core::{
    Action, ActionExecResult, BackendError, ControlBackend, DeviceDescriptor, HumanInputEvent,
    LatencyStats, RgbaFrame, StreamHandle, UiNode,
};

#[cfg(target_os = "linux")]
use mgo_core::{ConnectionState, DeviceCapabilities, Platform, TargetKind, validate_app_id};

/// Linux desktop backend (Direction A/D):
/// - X11 (`DISPLAY` set and `WAYLAND_DISPLAY` unset) via `xdotool` / `gtk-launch`
/// - Explicit Wayland fail-closed (never silently pretends Wayland input injection works).
pub struct LinuxDesktopBackend {
    node_id: String,
}

impl LinuxDesktopBackend {
    pub fn new(node_id: impl Into<String>) -> Self {
        Self {
            node_id: node_id.into(),
        }
    }

    pub fn evaluate_session_env(
        display: Option<&str>,
        wayland_display: Option<&str>,
    ) -> Result<(), String> {
        if wayland_display.is_some_and(|v| !v.trim().is_empty()) {
            return Err(
                "Wayland session detected; Linux input injection fails closed on Wayland".into(),
            );
        }
        if display.is_none_or(|v| v.trim().is_empty()) {
            return Err("DISPLAY not set; headless Linux desktop fails closed".into());
        }
        Ok(())
    }
}

#[async_trait]
impl ControlBackend for LinuxDesktopBackend {
    fn name(&self) -> &'static str {
        "linux-desktop"
    }

    async fn discover(&self) -> Vec<DeviceDescriptor> {
        #[cfg(target_os = "linux")]
        {
            let disp = std::env::var("DISPLAY").ok();
            let wayland = std::env::var("WAYLAND_DISPLAY").ok();
            let x11_ok = Self::evaluate_session_env(disp.as_deref(), wayland.as_deref());
            let (state, ready, detail) = match x11_ok {
                Ok(()) => (
                    ConnectionState::Ready,
                    true,
                    Some("X11 session detected (xdotool transport)".to_string()),
                ),
                Err(reason) => (ConnectionState::Unavailable, false, Some(reason)),
            };
            vec![DeviceDescriptor {
                id: "desktop:linux-local".to_string(),
                name: "Linux Local Desktop".to_string(),
                platform: Platform::Linux,
                target_kind: TargetKind::LocalDesktop,
                state,
                is_mock: false,
                width: 1920,
                height: 1080,
                node_id: self.node_id.clone(),
                remote_peer_id: None,
                capabilities: DeviceCapabilities {
                    video_stream: false,
                    screenshot_rgba: false,
                    ui_tree: false,
                    touch: false,
                    pointer: ready,
                    keyboard: ready,
                    text_input: ready,
                    launch_app: ready,
                    clipboard_readback: false,
                    human_preemption: true,
                },
                detail,
            }]
        }
        #[cfg(not(target_os = "linux"))]
        {
            let _ = &self.node_id;
            Vec::new()
        }
    }

    async fn start_stream(&self, _device_id: &str) -> Result<StreamHandle, BackendError> {
        Err(BackendError::Unavailable(
            "Linux continuous video stream not active".to_string(),
        ))
    }

    async fn stop_stream(&self, _device_id: &str) -> Result<(), BackendError> {
        Ok(())
    }

    async fn latest_rgba(&self, _device_id: &str) -> Result<RgbaFrame, BackendError> {
        Err(BackendError::Unavailable(
            "Linux RGBA capture unavailable on current session".to_string(),
        ))
    }

    async fn ui_tree(&self, _device_id: &str) -> Result<Vec<UiNode>, BackendError> {
        Ok(Vec::new())
    }

    async fn inject_human_input(
        &self,
        _device_id: &str,
        event: &HumanInputEvent,
    ) -> Result<(), BackendError> {
        #[cfg(target_os = "linux")]
        {
            Self::evaluate_session_env(
                std::env::var("DISPLAY").ok().as_deref(),
                std::env::var("WAYLAND_DISPLAY").ok().as_deref(),
            )
            .map_err(BackendError::Unavailable)?;

            let args: Vec<String> = match event {
                HumanInputEvent::PointerDown { x, y } => vec![
                    "mousemove".into(),
                    x.to_string(),
                    y.to_string(),
                    "mousedown".into(),
                    "1".into(),
                ],
                HumanInputEvent::PointerMove { x, y } => {
                    vec!["mousemove".into(), x.to_string(), y.to_string()]
                }
                HumanInputEvent::PointerUp { x, y } => vec![
                    "mousemove".into(),
                    x.to_string(),
                    y.to_string(),
                    "mouseup".into(),
                    "1".into(),
                ],
                HumanInputEvent::KeyPress { key } => vec!["key".into(), key.clone()],
            };
            let status = tokio::process::Command::new("xdotool")
                .args(&args)
                .status()
                .await
                .map_err(|e| BackendError::Unavailable(format!("xdotool failed: {e}")))?;
            if !status.success() {
                return Err(BackendError::Unavailable("xdotool exited non-zero".into()));
            }
            Ok(())
        }
        #[cfg(not(target_os = "linux"))]
        {
            let _ = event;
            Err(BackendError::Unavailable(
                "linux backend unavailable on non-Linux host".to_string(),
            ))
        }
    }

    async fn execute_action(
        &self,
        _device_id: &str,
        action: &Action,
        _simulate_unknown: bool,
    ) -> Result<ActionExecResult, BackendError> {
        #[cfg(target_os = "linux")]
        {
            Self::evaluate_session_env(
                std::env::var("DISPLAY").ok().as_deref(),
                std::env::var("WAYLAND_DISPLAY").ok().as_deref(),
            )
            .map_err(BackendError::Unavailable)?;

            if let Action::LaunchApp { app_id } = action {
                if !validate_app_id(app_id) {
                    return Err(BackendError::InvalidInput(format!(
                        "invalid app_id: {app_id}"
                    )));
                }
                let status = tokio::process::Command::new("gtk-launch")
                    .arg(app_id)
                    .status()
                    .await
                    .map_err(|e| BackendError::Unavailable(format!("gtk-launch failed: {e}")))?;
                if !status.success() {
                    return Err(BackendError::Unavailable(format!(
                        "gtk-launch {app_id} failed"
                    )));
                }
                return Ok(ActionExecResult::ok(format!("launched {app_id}")));
            }

            let args: Vec<String> = match action {
                Action::Tap { x, y } => vec![
                    "mousemove".into(),
                    x.to_string(),
                    y.to_string(),
                    "click".into(),
                    "1".into(),
                ],
                Action::Swipe { x1, y1, x2, y2, .. } => vec![
                    "mousemove".into(),
                    x1.to_string(),
                    y1.to_string(),
                    "mousedown".into(),
                    "1".into(),
                    "mousemove".into(),
                    x2.to_string(),
                    y2.to_string(),
                    "mouseup".into(),
                    "1".into(),
                ],
                Action::Key { key } => vec!["key".into(), key.clone()],
                Action::Text { text } => vec!["type".into(), "--".into(), text.clone()],
                Action::Home | Action::Back => vec!["key".into(), "Escape".into()],
                Action::LaunchApp { .. } => unreachable!(),
            };
            let status = tokio::process::Command::new("xdotool")
                .args(&args)
                .status()
                .await
                .map_err(|e| BackendError::Unavailable(format!("xdotool failed: {e}")))?;
            if !status.success() {
                return Err(BackendError::Unavailable("xdotool failed".into()));
            }
            Ok(ActionExecResult::ok("linux xdotool action sent"))
        }
        #[cfg(not(target_os = "linux"))]
        {
            let _ = action;
            Err(BackendError::Unavailable(
                "linux backend unavailable on non-Linux host".to_string(),
            ))
        }
    }

    async fn latency_stats(&self, _device_id: &str) -> LatencyStats {
        LatencyStats::default()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn wayland_and_headless_fail_closed() {
        assert!(LinuxDesktopBackend::evaluate_session_env(Some(":0"), None).is_ok());
        assert!(LinuxDesktopBackend::evaluate_session_env(Some(":0"), Some("wayland-0")).is_err());
        assert!(LinuxDesktopBackend::evaluate_session_env(None, None).is_err());
    }
}
