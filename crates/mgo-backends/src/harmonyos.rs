use async_trait::async_trait;
use mgo_core::{
    Action, ActionExecResult, BackendError, ConnectionState, ControlBackend, DeviceCapabilities,
    DeviceDescriptor, HumanInputEvent, LatencyStats, Platform, RgbaFrame, StreamHandle, TargetKind,
    UiNode, decode_png_to_rgba, now_ms, validate_app_id,
};
use std::path::{Path, PathBuf};
use tokio::process::Command;

pub fn discover_hdc_binary() -> Option<PathBuf> {
    if let Ok(env_bin) = std::env::var("HDC_BIN") {
        let p = PathBuf::from(env_bin);
        if p.is_file() {
            return Some(p);
        }
    }
    if let Ok(path_var) = std::env::var("PATH") {
        for dir in std::env::split_paths(&path_var) {
            let candidate = dir.join(if cfg!(windows) { "hdc.exe" } else { "hdc" });
            if candidate.is_file() {
                return Some(candidate);
            }
        }
    }
    None
}

pub fn parse_hdc_targets(stdout: &str) -> Vec<String> {
    stdout
        .lines()
        .map(str::trim)
        .filter(|l| !l.is_empty() && !l.eq_ignore_ascii_case("[Empty]"))
        .map(ToString::to_string)
        .collect()
}

/// Strictly validates a HarmonyOS `uitest uiInput keyEvent` key name or numeric keycode.
/// Only ASCII alphanumeric + `_` (1..=32 chars) are permitted to prevent remote shell injection.
pub fn validate_harmony_key(key: &str) -> Result<String, BackendError> {
    let trimmed = key.trim();
    if trimmed.is_empty() || trimmed.len() > 32 {
        return Err(BackendError::InvalidInput(format!(
            "invalid HarmonyOS key length: {key:?}"
        )));
    }
    if !trimmed
        .bytes()
        .all(|b| b.is_ascii_alphanumeric() || b == b'_')
    {
        return Err(BackendError::InvalidInput(format!(
            "HarmonyOS key contains forbidden characters: {key:?}"
        )));
    }
    Ok(trimmed.to_string())
}

/// POSIX single-quotes `text` for safe transport over `hdc shell ...`, rejecting NUL
/// and ASCII control characters (`0x00..=0x1f`, `0x7f`).
pub fn posix_single_quote(text: &str) -> Result<String, BackendError> {
    if text.bytes().any(|b| b < 0x20 || b == 0x7f) {
        return Err(BackendError::InvalidInput(
            "HarmonyOS input text contains NUL or ASCII control characters".to_string(),
        ));
    }
    let mut out = String::with_capacity(text.len() + 2);
    out.push('\'');
    for ch in text.chars() {
        if ch == '\'' {
            out.push_str("'\\''");
        } else {
            out.push(ch);
        }
    }
    out.push('\'');
    Ok(out)
}

/// HarmonyOS backend via `hdc` (`hdc list targets`, `hdc shell uitest`, `snapshot_display`, `aa start`).
/// Fails closed cleanly whenever `hdc` is unavailable.
pub struct HarmonyOsBackend {
    node_id: String,
    hdc_bin: Option<PathBuf>,
}

impl HarmonyOsBackend {
    pub fn new(node_id: impl Into<String>) -> Self {
        Self {
            node_id: node_id.into(),
            hdc_bin: discover_hdc_binary(),
        }
    }

    fn hdc(&self) -> Result<&Path, BackendError> {
        self.hdc_bin
            .as_deref()
            .ok_or_else(|| BackendError::Unavailable("hdc binary not found".to_string()))
    }

    fn parse_target(device_id: &str) -> &str {
        device_id.strip_prefix("harmony:").unwrap_or(device_id)
    }
}

#[async_trait]
impl ControlBackend for HarmonyOsBackend {
    fn name(&self) -> &'static str {
        "harmonyos"
    }

    async fn discover(&self) -> Vec<DeviceDescriptor> {
        let Some(hdc) = self.hdc_bin.as_ref() else {
            return Vec::new();
        };
        let Ok(out) = Command::new(hdc).args(["list", "targets"]).output().await else {
            return Vec::new();
        };
        if !out.status.success() {
            return Vec::new();
        }
        parse_hdc_targets(&String::from_utf8_lossy(&out.stdout))
            .into_iter()
            .map(|target| DeviceDescriptor {
                id: format!("harmony:{target}"),
                name: format!("HarmonyOS ({target})"),
                platform: Platform::HarmonyOs,
                target_kind: TargetKind::AttachedPhone,
                state: ConnectionState::Ready,
                is_mock: false,
                width: 1080,
                height: 2340,
                node_id: self.node_id.clone(),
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
                detail: Some("hdc uitest/snapshot_display transport (hardware unverified)".into()),
            })
            .collect()
    }

    async fn start_stream(&self, device_id: &str) -> Result<StreamHandle, BackendError> {
        Err(BackendError::Unavailable(format!(
            "HarmonyOS continuous H.264 stream for {device_id} not yet configured; use snapshot_display observe"
        )))
    }

    async fn stop_stream(&self, _device_id: &str) -> Result<(), BackendError> {
        Ok(())
    }

    async fn latest_rgba(&self, device_id: &str) -> Result<RgbaFrame, BackendError> {
        let hdc = self.hdc()?;
        let target = Self::parse_target(device_id);
        let remote = "/data/local/tmp/mgo_snap.png";
        let local = std::env::temp_dir().join(format!("mgo-hdc-{}.png", uuid::Uuid::new_v4()));
        let cap = Command::new(hdc)
            .args(["-t", target, "shell", "snapshot_display", "-f", remote])
            .output()
            .await
            .map_err(|e| BackendError::Unavailable(format!("hdc snapshot_display failed: {e}")))?;
        if !cap.status.success() {
            return Err(BackendError::Unavailable(
                "hdc snapshot_display returned error".to_string(),
            ));
        }
        let pull = Command::new(hdc)
            .args([
                "-t",
                target,
                "file",
                "recv",
                remote,
                local.to_string_lossy().as_ref(),
            ])
            .output()
            .await
            .map_err(|e| BackendError::Unavailable(format!("hdc file recv failed: {e}")))?;
        if !pull.status.success() {
            return Err(BackendError::Unavailable(
                "hdc file recv failed".to_string(),
            ));
        }
        let bytes = std::fs::read(&local).map_err(|e| BackendError::Internal(e.to_string()))?;
        let _ = std::fs::remove_file(&local);
        decode_png_to_rgba(&bytes, now_ms()).map_err(BackendError::Internal)
    }

    async fn ui_tree(&self, device_id: &str) -> Result<Vec<UiNode>, BackendError> {
        let hdc = self.hdc()?;
        let target = Self::parse_target(device_id);
        let out = Command::new(hdc)
            .args([
                "-t",
                target,
                "shell",
                "uitest",
                "dumpLayout",
                "-p",
                "/data/local/tmp/mgo_layout.json",
            ])
            .output()
            .await
            .map_err(|e| BackendError::Unavailable(format!("hdc uitest dumpLayout failed: {e}")))?;
        if !out.status.success() {
            return Err(BackendError::Unavailable(
                "hdc uitest dumpLayout failed".to_string(),
            ));
        }
        Ok(Vec::new())
    }

    async fn inject_human_input(
        &self,
        device_id: &str,
        event: &HumanInputEvent,
    ) -> Result<(), BackendError> {
        let hdc = self.hdc()?;
        let target = Self::parse_target(device_id);
        match event {
            HumanInputEvent::PointerDown { x, y } => {
                let status = Command::new(hdc)
                    .args([
                        "-t",
                        target,
                        "shell",
                        "uitest",
                        "uiInput",
                        "click",
                        &x.to_string(),
                        &y.to_string(),
                    ])
                    .status()
                    .await
                    .map_err(|e| BackendError::Unavailable(e.to_string()))?;
                if !status.success() {
                    return Err(BackendError::Unavailable(
                        "hdc uitest click failed".to_string(),
                    ));
                }
            }
            HumanInputEvent::PointerMove { .. } | HumanInputEvent::PointerUp { .. } => {}
            HumanInputEvent::KeyPress { key } => {
                let safe_key = validate_harmony_key(key)?;
                let status = Command::new(hdc)
                    .args([
                        "-t", target, "shell", "uitest", "uiInput", "keyEvent", &safe_key,
                    ])
                    .status()
                    .await
                    .map_err(|e| BackendError::Unavailable(e.to_string()))?;
                if !status.success() {
                    return Err(BackendError::Unavailable(
                        "hdc uitest keyEvent failed".to_string(),
                    ));
                }
            }
        }
        Ok(())
    }

    async fn execute_action(
        &self,
        device_id: &str,
        action: &Action,
        _simulate_unknown: bool,
    ) -> Result<ActionExecResult, BackendError> {
        let hdc = self.hdc()?;
        let target = Self::parse_target(device_id);
        let args: Vec<String> = match action {
            Action::Tap { x, y } => vec![
                "uitest".into(),
                "uiInput".into(),
                "click".into(),
                x.to_string(),
                y.to_string(),
            ],
            Action::Swipe {
                x1,
                y1,
                x2,
                y2,
                duration_ms,
            } => vec![
                "uitest".into(),
                "uiInput".into(),
                "swipe".into(),
                x1.to_string(),
                y1.to_string(),
                x2.to_string(),
                y2.to_string(),
                (*duration_ms).max(100).to_string(),
            ],
            Action::Home => vec![
                "uitest".into(),
                "uiInput".into(),
                "keyEvent".into(),
                "Home".into(),
            ],
            Action::Back => vec![
                "uitest".into(),
                "uiInput".into(),
                "keyEvent".into(),
                "Back".into(),
            ],
            Action::Key { key } => {
                let safe_key = validate_harmony_key(key)?;
                vec![
                    "uitest".into(),
                    "uiInput".into(),
                    "keyEvent".into(),
                    safe_key,
                ]
            }
            Action::Text { text } => {
                let quoted = posix_single_quote(text)?;
                vec![
                    "uitest".into(),
                    "uiInput".into(),
                    "inputText".into(),
                    "0".into(),
                    "0".into(),
                    quoted,
                ]
            }
            Action::LaunchApp { app_id } => {
                if !validate_app_id(app_id) {
                    return Err(BackendError::InvalidInput(format!(
                        "invalid HarmonyOS bundle name: {app_id}"
                    )));
                }
                vec!["aa".into(), "start".into(), "-b".into(), app_id.clone()]
            }
        };

        let out = Command::new(hdc)
            .args(["-t", target, "shell"])
            .args(&args)
            .output()
            .await
            .map_err(|e| BackendError::Unavailable(format!("hdc shell failed: {e}")))?;
        if !out.status.success() {
            return Err(BackendError::Unavailable(format!(
                "hdc action failed: {}",
                String::from_utf8_lossy(&out.stderr).trim()
            )));
        }
        Ok(ActionExecResult::ok("hdc action executed"))
    }

    async fn latency_stats(&self, _device_id: &str) -> LatencyStats {
        LatencyStats::default()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_hdc_targets() {
        assert!(parse_hdc_targets("[Empty]\n").is_empty());
        assert_eq!(
            parse_hdc_targets("ABC123\nDEF456\n"),
            vec!["ABC123", "DEF456"]
        );
    }

    #[test]
    fn harmony_key_validation_blocks_shell_injection() {
        assert_eq!(validate_harmony_key("Home").unwrap(), "Home");
        assert_eq!(validate_harmony_key("KEY_2054").unwrap(), "KEY_2054");
        for bad in [
            "",
            "Home; id",
            "Back | cat /etc/passwd",
            "$(reboot)",
            "`whoami`",
            "Home\nid",
            "a'b",
            "a\"b",
        ] {
            assert!(
                validate_harmony_key(bad).is_err(),
                "expected key rejection for {bad:?}"
            );
        }
    }

    #[test]
    fn posix_single_quote_neutralizes_metacharacters_and_rejects_controls() {
        assert_eq!(
            posix_single_quote("hello; $(id) | `uname`").unwrap(),
            "'hello; $(id) | `uname`'"
        );
        assert_eq!(posix_single_quote("it's ok").unwrap(), "'it'\\''s ok'");
        assert!(posix_single_quote("bad\nline").is_err());
        assert!(posix_single_quote("bad\0nul").is_err());
        assert!(posix_single_quote("bad\x1besc").is_err());
    }
}
