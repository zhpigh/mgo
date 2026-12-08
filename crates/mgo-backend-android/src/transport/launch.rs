//! USB-only package launch primitive. No other intent shape or shell is exposed.
use super::{AdbTransport, AndroidError, run_command};
use crate::device::AndroidFrame;
use mgo_core::{Action, phase1::action::AppPackage};
use std::{sync::Arc, time::Instant};

const MAIN: &str = "android.intent.action.MAIN";
const LAUNCHER: &str = "android.intent.category.LAUNCHER";

/// Not serializable; contains device identity and the private launcher component.
/// Select by exact serial AND numeric transport id from the same listing, not
/// a discovery index. Require positive USB evidence; no Wi-Fi/emulator fallback.
#[derive(Clone)]
pub struct UsbLaunch {
    adb: Arc<AdbTransport>,
    serial: String,
    transport: String,
    component: String,
    package: Option<AppPackage>,
}

impl UsbLaunch {
    pub fn prepare(
        adb_path: String,
        serial: String,
        transport: u64,
        package: AppPackage,
        deadline: Instant,
    ) -> Result<Self, AndroidError> {
        let mut launch = Self::prepare_bound(adb_path, serial, transport, deadline)?;
        launch.package = Some(package);
        launch.component = launch.resolve(deadline)?;
        Ok(launch)
    }

    /// Prepare the same exact USB identity for frame/input delivery without
    /// resolving or retaining an application package.
    pub fn prepare_input(
        adb_path: String,
        serial: String,
        transport: u64,
        deadline: Instant,
    ) -> Result<Self, AndroidError> {
        Self::prepare_bound(adb_path, serial, transport, deadline)
    }

    fn prepare_bound(
        adb_path: String,
        serial: String,
        transport: u64,
        deadline: Instant,
    ) -> Result<Self, AndroidError> {
        if transport == 0
            || serial.is_empty()
            || serial.len() > 128
            || !serial
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.'))
            || serial.starts_with("emulator-")
        {
            return Err(AndroidError::InvalidRequest);
        }
        let launch = Self {
            adb: Arc::new(AdbTransport::new(adb_path)),
            serial,
            transport: transport.to_string(),
            component: String::new(),
            package: None,
        };
        launch.check_target(deadline)?;
        Ok(launch)
    }

    fn output_bytes(
        &self,
        args: &[&str],
        deadline: Instant,
        max_output: usize,
    ) -> Result<Vec<u8>, AndroidError> {
        let mut cmd = self.adb.adb();
        // Do not redirect an explicitly selected local device to a remote ADB server.
        cmd.env_clear()
            .args(["-H", "127.0.0.1", "-P", "5037"])
            .args(args);
        run_command(
            cmd,
            deadline
                .checked_duration_since(Instant::now())
                .ok_or(AndroidError::Timeout)?,
            max_output,
        )
    }

    fn output(&self, args: &[&str], deadline: Instant) -> Result<String, AndroidError> {
        String::from_utf8(self.output_bytes(args, deadline, 32768)?)
            .map_err(|_| AndroidError::InvalidData)
    }

    fn check_target(&self, deadline: Instant) -> Result<(), AndroidError> {
        let output = self.output(&["devices", "-l"], deadline)?;
        let mut rows = output.lines();
        if rows.next() != Some("List of devices attached") {
            return Err(AndroidError::InvalidData);
        }
        let pin = format!("transport_id:{}", self.transport);
        let mut found = false;
        for row in rows.filter(|line| !line.is_empty()) {
            let mut fields = row.split_ascii_whitespace();
            let serial = fields.next();
            let state = fields.next();
            let rest: Vec<_> = fields.collect();
            if serial != Some(self.serial.as_str()) && !rest.contains(&pin.as_str()) {
                continue;
            }
            if found
                || serial != Some(self.serial.as_str())
                || state != Some("device")
                || !rest.contains(&pin.as_str())
                || rest
                    .iter()
                    .filter(|f| f.starts_with("transport_id:"))
                    .count()
                    != 1
                || !rest
                    .iter()
                    .any(|f| f.strip_prefix("usb:").is_some_and(|usb| !usb.is_empty()))
            {
                return Err(AndroidError::InvalidRequest);
            }
            found = true;
        }
        if found {
            Ok(())
        } else {
            Err(AndroidError::TransportDisconnected)
        }
    }

    fn resolve(&self, deadline: Instant) -> Result<String, AndroidError> {
        let package_name = self.package.as_ref().ok_or(AndroidError::InvalidRequest)?;
        let output = self.output(
            &[
                "-t",
                &self.transport,
                "shell",
                "cmd",
                "package",
                "query-activities",
                "--components",
                "--user",
                "0",
                "-a",
                MAIN,
                "-c",
                LAUNCHER,
                "-p",
                package_name.as_str(),
            ],
            deadline,
        )?;
        let mut lines = output.lines();
        let line = lines.next().ok_or(AndroidError::InvalidData)?;
        let (package, name) = line.split_once('/').ok_or(AndroidError::InvalidData)?;
        let name = name.strip_prefix('.').unwrap_or(name);
        if lines.next().is_some()
            || package != package_name.as_str()
            || name.len() > 255
            || !name.split('.').all(|segment| {
                let mut bytes = segment.bytes();
                bytes
                    .next()
                    .is_some_and(|b| b.is_ascii_alphabetic() || b == b'_')
                    && bytes.all(|b| b.is_ascii_alphanumeric() || b == b'_')
            })
        {
            return Err(AndroidError::InvalidData);
        }
        Ok(line.to_string())
    }

    /// Called under the daemon's serialized dispatch gate. A failure after
    /// spawning start is not a negative receipt. Never retry it here.
    pub fn start_once(
        &self,
        package: &AppPackage,
        deadline: Instant,
        authorized: impl FnOnce() -> bool,
    ) -> Result<(), AndroidError> {
        if self.package.as_ref() != Some(package) {
            return Err(AndroidError::InvalidRequest);
        }
        self.check_target(deadline)?;
        if self.resolve(deadline)? != self.component {
            return Err(AndroidError::InvalidData);
        }
        // Restrict both lookup and start to user 0; do not switch users. An
        // inactive/non-owner user is not a suitable target for this candidate.
        if self
            .output(
                &["-t", &self.transport, "shell", "am", "get-current-user"],
                deadline,
            )?
            .lines()
            .collect::<Vec<_>>()
            != ["0"]
        {
            return Err(AndroidError::InvalidRequest);
        }
        if !authorized() {
            return Err(AndroidError::InvalidRequest);
        }
        let output = self.output(
            &[
                "-t",
                &self.transport,
                "shell",
                "am",
                "start",
                "-W",
                "--user",
                "0",
                "-a",
                MAIN,
                "-c",
                LAUNCHER,
                "-n",
                &self.component,
            ],
            deadline,
        )?;
        // Narrow am -W grammar; no mere local exit 0 / Starting: prefix or
        // unrelated Activity qualifies. Do not infer foreground from this.
        let mut ok = false;
        let mut target = false;
        let mut complete = false;
        for line in output.lines() {
            if complete {
                return Err(AndroidError::InvalidData);
            }
            if line == "Status: ok" && !ok {
                ok = true;
            } else if line.strip_prefix("Activity: ") == Some(self.component.as_str()) && !target {
                target = true;
            } else if line == "Complete" {
                complete = true;
            } else if !line.starts_with("Starting: Intent { ")
                && !line.starts_with("LaunchState: ")
                && !["ThisTime: ", "TotalTime: ", "WaitTime: "]
                    .iter()
                    .any(|prefix| {
                        line.strip_prefix(prefix)
                            .is_some_and(|s| s.parse::<u64>().is_ok())
                    })
            {
                return Err(AndroidError::InvalidData);
            }
        }
        if ok && target && complete {
            Ok(())
        } else {
            Err(AndroidError::InvalidData)
        }
    }

    /// Deliver a device-domain human action through this exact USB binding.
    /// The authorization check runs after fresh device identity validation and
    /// immediately before the bounded ADB input command.
    pub fn dispatch_input(
        &self,
        action: &Action,
        deadline: Instant,
        authorized: impl FnOnce() -> bool,
    ) -> Result<(), AndroidError> {
        self.check_target(deadline)?;
        let command = match action {
            Action::Tap { x, y } => format!("input tap {x} {y}"),
            Action::Swipe { x1, y1, x2, y2 } => {
                format!("input swipe {x1} {y1} {x2} {y2}")
            }
            Action::InputText { text } => {
                if text.len() > 65_536 {
                    return Err(AndroidError::InvalidRequest);
                }
                format!("input text {}", quote_shell(text))
            }
            Action::PressKey { key } => {
                if !key
                    .bytes()
                    .all(|byte| byte.is_ascii_alphanumeric() || byte == b'_')
                    || key.is_empty()
                    || key.len() > 64
                {
                    return Err(AndroidError::InvalidRequest);
                }
                format!("input keyevent {key}")
            }
        };
        if !authorized() {
            return Err(AndroidError::InvalidRequest);
        }
        self.output(&["-t", &self.transport, "shell", &command], deadline)?;
        Ok(())
    }

    /// Capture one frame from this exact USB binding. Bytes are returned only
    /// to the in-memory caller and are never logged or persisted.
    pub fn capture_frame(&self, deadline: Instant) -> Result<AndroidFrame, AndroidError> {
        self.check_target(deadline)?;
        let bytes = self.output_bytes(
            &["-t", &self.transport, "exec-out", "screencap", "-p"],
            deadline,
            crate::device::MAX_FRAME_BYTES,
        )?;
        let (width, height) = super::png_dimensions(&bytes)?;
        Ok(AndroidFrame {
            sequence: 0,
            width,
            height,
            encoding: "png".into(),
            captured_at_ms: super::now_ms(),
            bytes,
        })
    }
}

fn quote_shell(value: &str) -> String {
    format!("'{}'", value.replace('\'', "'\\''"))
}
