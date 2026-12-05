use mgo_core::{Action, Backend, Capability, ControlError};
use serde::Serialize;
use std::{
    process::{Command, Stdio},
    time::Duration,
};

#[derive(Debug, Serialize)]
pub struct AndroidProbe {
    pub adb: bool,
    pub scrcpy: bool,
    pub devices: Vec<String>,
    pub real_device: bool,
}
pub fn detect() -> AndroidProbe {
    let adb = Command::new("adb")
        .arg("version")
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .map(|s| s.success())
        .unwrap_or(false);
    let scrcpy = Command::new("scrcpy")
        .arg("--version")
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .map(|s| s.success())
        .unwrap_or(false);
    let devices = if adb {
        Command::new("adb")
            .args(["devices", "-l"])
            .output()
            .ok()
            .map(|o| {
                String::from_utf8_lossy(&o.stdout)
                    .lines()
                    .skip(1)
                    .filter_map(|l| l.split_whitespace().next().map(str::to_string))
                    .filter(|s| !s.is_empty())
                    .collect()
            })
            .unwrap_or_default()
    } else {
        vec![]
    };
    AndroidProbe {
        adb,
        scrcpy,
        real_device: devices.iter().any(|d| !d.contains("emulator")),
        devices,
    }
}
/// Read-only detection only. Real injection is deliberately not implemented in Phase 0.
/// This prevents accidental host-pointer automation or untested real-device side effects.
pub struct AdbProbeBackend;
impl Backend for AdbProbeBackend {
    fn capabilities(&self) -> Vec<Capability> {
        vec![Capability::ScreenStream]
    }
    fn execute(&self, _: &Action, _: Duration) -> Result<(), ControlError> {
        Err(ControlError::BackendUnavailable)
    }
}
