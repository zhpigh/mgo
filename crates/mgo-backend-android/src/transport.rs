//! Independent ADB transport implementation.
//!
//! Only public ADB command behavior is used. No third-party protocol source or
//! mirror-window input is involved.

use crate::{
    AndroidError,
    device::{
        AndroidConnectRequest, AndroidDeviceDescriptor, AndroidFrame, AndroidTransport,
        AndroidUiTree, TransportKind, TrustState, UiNode,
    },
};
use mgo_core::Action;
use std::{
    collections::BTreeMap,
    io::Read,
    process::{Command, Stdio},
    sync::{
        Mutex,
        atomic::{AtomicU64, Ordering},
    },
    time::{Duration, SystemTime, UNIX_EPOCH},
};

pub const ANDROID_PROTOCOL_VERSION: &str = "1.0";
pub const MAX_ADB_OUTPUT_BYTES: usize = 4 * 1024 * 1024;
pub const MAX_UI_TREE_BYTES: usize = 1024 * 1024;
pub const MAX_UI_NODES: usize = 4096;

pub mod launch;
#[cfg(unix)]
pub mod trust;

#[derive(Default)]
struct ConnectionState {
    serials: BTreeMap<String, String>,
    next_id: u64,
    connected_serial: Option<String>,
    connected_transport: Option<TransportKind>,
}

/// One parsed `adb devices -l` row. Device ids are assigned by the stateful
/// discovery wrapper, so this stays a pure parser.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct AdbDeviceLine {
    pub serial: String,
    pub online: bool,
    pub trust: TrustState,
    pub transport: TransportKind,
}

/// Parse the output of `adb devices -l` (the first line is the header).
///
/// Pure and deterministic: `unauthorized` maps to `PairingRequired` and is
/// never online, so the fail-closed trust decision can be tested with a
/// fixture instead of a real device or a real adb process.
pub(crate) fn parse_devices_output(text: &str) -> Vec<AdbDeviceLine> {
    let mut devices = Vec::new();
    for line in text.lines().skip(1) {
        let mut fields = line.split_whitespace();
        let Some(serial) = fields.next() else {
            continue;
        };
        let adb_state = fields.next().unwrap_or("offline");
        let (online, trust) = match adb_state {
            "device" => (true, TrustState::Trusted),
            "unauthorized" => (false, TrustState::PairingRequired),
            "offline" => (false, TrustState::Unknown),
            _ => (false, TrustState::Unknown),
        };
        devices.push(AdbDeviceLine {
            serial: serial.to_string(),
            online,
            trust,
            transport: if serial.contains(':') {
                TransportKind::LanAdb
            } else {
                TransportKind::UsbAdb
            },
        });
    }
    devices
}

pub struct AdbTransport {
    adb_path: String,
    state: Mutex<ConnectionState>,
    frame_sequence: AtomicU64,
}

#[cfg(test)]
thread_local! {
    static CONNECTED_DEVICE_ID_PROBE: std::cell::Cell<Option<Box<dyn FnOnce()>>> = const { std::cell::Cell::new(None) };
}

impl AdbTransport {
    pub fn new(adb_path: impl Into<String>) -> Self {
        Self {
            adb_path: adb_path.into(),
            state: Mutex::new(ConnectionState::default()),
            frame_sequence: AtomicU64::new(1),
        }
    }

    fn adb(&self) -> Command {
        let mut command = Command::new(&self.adb_path);
        command
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .stdin(Stdio::null());
        command
    }

    pub fn is_connected(&self) -> bool {
        self.state.lock().unwrap().connected_serial.is_some()
    }

    #[cfg(test)]
    pub(crate) fn on_next_connected_device_id(probe: impl FnOnce() + 'static) {
        CONNECTED_DEVICE_ID_PROBE.set(Some(Box::new(probe)));
    }

    pub fn connected_device_id(&self) -> Option<String> {
        let state = self.state.lock().unwrap();
        #[cfg(test)]
        if let Some(probe) = CONNECTED_DEVICE_ID_PROBE.take() {
            probe();
        }
        let serial = state.connected_serial.as_ref()?;
        state
            .serials
            .iter()
            .find(|(_, value)| *value == serial)
            .map(|(id, _)| id.clone())
    }

    /// Reopen the last selected USB or LAN ADB transport. LAN reconnect uses
    /// the already-paired endpoint retained by the opaque device mapping.
    pub fn reconnect(&self, timeout: Duration) -> Result<AndroidDeviceDescriptor, AndroidError> {
        let (device_id, transport, serial) = {
            let state = self.state.lock().map_err(|_| AndroidError::BackendFailed)?;
            let serial = state
                .connected_serial
                .clone()
                .ok_or(AndroidError::TransportDisconnected)?;
            let transport = state
                .connected_transport
                .ok_or(AndroidError::TransportDisconnected)?;
            let device_id = state
                .serials
                .iter()
                .find(|(_, value)| **value == serial)
                .map(|(id, _)| id.clone())
                .ok_or(AndroidError::TransportDisconnected)?;
            (device_id, transport, serial)
        };
        if transport == TransportKind::LanAdb {
            let mut command = self.adb();
            command.arg("connect").arg(&serial);
            run_command(command, timeout, MAX_ADB_OUTPUT_BYTES)?;
        }
        let request = AndroidConnectRequest {
            device_id,
            transport,
            endpoint: (transport == TransportKind::LanAdb).then_some(serial),
            expected_protocol_version: ANDROID_PROTOCOL_VERSION.into(),
        };
        self.connect(&request, timeout)
    }

    fn serial_for(&self, device_id: &str) -> Result<String, AndroidError> {
        self.state
            .lock()
            .unwrap()
            .serials
            .get(device_id)
            .cloned()
            .ok_or(AndroidError::InvalidRequest)
    }

    fn shell(&self, serial: &str, script: &str) -> Command {
        let mut command = self.adb();
        command.args(["-s", serial, "shell", script]);
        command
    }
}

impl AndroidTransport for AdbTransport {
    fn kind(&self) -> TransportKind {
        TransportKind::UsbAdb
    }

    fn discover(&self, timeout: Duration) -> Result<Vec<AndroidDeviceDescriptor>, AndroidError> {
        let mut command = self.adb();
        command.arg("devices").arg("-l");
        let output = run_command(command, timeout, MAX_ADB_OUTPUT_BYTES)?;
        let text = String::from_utf8(output).map_err(|_| AndroidError::InvalidData)?;
        let parsed = parse_devices_output(&text);
        let mut state = self.state.lock().unwrap();
        let mut devices = Vec::with_capacity(parsed.len());
        for line in parsed {
            let device_id = if let Some(existing) = state
                .serials
                .iter()
                .find(|(_, serial)| serial.as_str() == line.serial)
                .map(|(id, _)| id.clone())
            {
                existing
            } else {
                state.next_id = state.next_id.saturating_add(1);
                let id = format!("android-{}", state.next_id);
                state.serials.insert(id.clone(), line.serial);
                id
            };
            devices.push(AndroidDeviceDescriptor {
                device_id,
                transport: line.transport,
                online: line.online,
                trust: line.trust,
                protocol_version: ANDROID_PROTOCOL_VERSION.into(),
            });
        }
        devices.sort_by(|left, right| left.device_id.cmp(&right.device_id));
        Ok(devices)
    }

    fn connect(
        &self,
        request: &AndroidConnectRequest,
        timeout: Duration,
    ) -> Result<AndroidDeviceDescriptor, AndroidError> {
        if request.expected_protocol_version != ANDROID_PROTOCOL_VERSION {
            return Err(AndroidError::VersionMismatch);
        }
        if request.transport == TransportKind::LanAdb {
            let endpoint = request
                .endpoint
                .as_deref()
                .ok_or(AndroidError::InvalidRequest)?;
            if !valid_lan_endpoint(endpoint) {
                return Err(AndroidError::InvalidRequest);
            }
            let mut command = self.adb();
            command.arg("connect").arg(endpoint);
            run_command(command, timeout, MAX_ADB_OUTPUT_BYTES)?;
        } else if request.transport != TransportKind::UsbAdb {
            return Err(AndroidError::InvalidRequest);
        }
        let devices = self.discover(timeout)?;
        let mut descriptor = devices
            .into_iter()
            .find(|device| device.device_id == request.device_id)
            .ok_or(AndroidError::TransportDisconnected)?;
        if descriptor.transport != request.transport {
            return Err(AndroidError::InvalidRequest);
        }
        match descriptor.trust {
            TrustState::PairingRequired => return Err(AndroidError::PairingRequired),
            TrustState::Revoked => return Err(AndroidError::TrustRevoked),
            TrustState::Unknown if !descriptor.online => {
                return Err(AndroidError::TransportDisconnected);
            }
            _ => {}
        }
        let serial = self.serial_for(&descriptor.device_id)?;
        let sdk = run_command(
            self.shell(&serial, "getprop ro.build.version.sdk"),
            timeout,
            64,
        )?;
        let sdk = String::from_utf8(sdk).map_err(|_| AndroidError::InvalidData)?;
        if sdk.trim().parse::<u32>().unwrap_or(0) < 23 {
            return Err(AndroidError::VersionMismatch);
        }
        descriptor.protocol_version = ANDROID_PROTOCOL_VERSION.into();
        let mut state = self.state.lock().unwrap();
        state.connected_serial = Some(serial);
        state.connected_transport = Some(request.transport);
        Ok(descriptor)
    }

    fn capture_frame(&self, timeout: Duration) -> Result<AndroidFrame, AndroidError> {
        let serial = self
            .state
            .lock()
            .unwrap()
            .connected_serial
            .clone()
            .ok_or(AndroidError::TransportDisconnected)?;
        let mut command = self.adb();
        command.args(["-s", &serial, "exec-out", "screencap", "-p"]);
        let bytes = run_command(command, timeout, MAX_ADB_OUTPUT_BYTES)?;
        if bytes.len() > crate::device::MAX_FRAME_BYTES {
            return Err(AndroidError::FrameTooLarge);
        }
        let (width, height) = png_dimensions(&bytes)?;
        Ok(AndroidFrame {
            sequence: self.frame_sequence.fetch_add(1, Ordering::SeqCst),
            width,
            height,
            encoding: "png".into(),
            captured_at_ms: now_ms(),
            bytes,
        })
    }

    fn snapshot_ui_tree(&self, timeout: Duration) -> Result<AndroidUiTree, AndroidError> {
        let serial = self
            .state
            .lock()
            .unwrap()
            .connected_serial
            .clone()
            .ok_or(AndroidError::TransportDisconnected)?;
        let mut command = self.adb();
        command.args(["-s", &serial, "exec-out", "uiautomator", "dump", "/dev/tty"]);
        let bytes = run_command(command, timeout, MAX_UI_TREE_BYTES)?;
        if bytes.len() > MAX_UI_TREE_BYTES {
            return Err(AndroidError::UiTreeTooLarge);
        }
        let xml = String::from_utf8(bytes).map_err(|_| AndroidError::InvalidData)?;
        Ok(AndroidUiTree {
            revision: self.frame_sequence.fetch_add(1, Ordering::SeqCst),
            captured_at_ms: now_ms(),
            nodes: parse_ui_xml(&xml)?,
        })
    }

    fn execute_device_input(&self, action: &Action, timeout: Duration) -> Result<(), AndroidError> {
        let serial = self
            .state
            .lock()
            .unwrap()
            .connected_serial
            .clone()
            .ok_or(AndroidError::TransportDisconnected)?;
        let script = match action {
            Action::Tap { x, y } => format!("input tap {x} {y}"),
            Action::Swipe { x1, y1, x2, y2 } => format!("input swipe {x1} {y1} {x2} {y2}"),
            Action::InputText { text } => {
                if text.len() > 65_536 {
                    return Err(AndroidError::InvalidRequest);
                }
                format!("input text {}", shell_quote(text))
            }
            Action::PressKey { key } => {
                if !valid_key_name(key) {
                    return Err(AndroidError::InvalidRequest);
                }
                format!("input keyevent {key}")
            }
        };
        run_command(self.shell(&serial, &script), timeout, 1024)?;
        Ok(())
    }

    fn shutdown(&self) -> Result<(), AndroidError> {
        let (serial, transport) = {
            let mut state = self.state.lock().unwrap();
            (
                state.connected_serial.take(),
                state.connected_transport.take(),
            )
        };
        if let (Some(serial), Some(TransportKind::LanAdb)) = (serial, transport) {
            let mut command = self.adb();
            command.arg("disconnect").arg(serial);
            run_command(command, Duration::from_secs(5), 1024)?;
        }
        Ok(())
    }
}

impl AdbTransport {
    pub fn pair(
        &self,
        endpoint: &str,
        pairing_code: &str,
        timeout: Duration,
    ) -> Result<(), AndroidError> {
        if !valid_lan_endpoint(endpoint) || pairing_code.len() < 4 || pairing_code.len() > 16 {
            return Err(AndroidError::InvalidRequest);
        }
        let mut command = self.adb();
        command.arg("pair").arg(endpoint).arg(pairing_code);
        run_command(command, timeout, 1024)?;
        self.discover(timeout)?;
        Ok(())
    }
}

fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_millis() as u64)
        .unwrap_or(0)
}

fn run_command(
    mut command: Command,
    timeout: Duration,
    max_output: usize,
) -> Result<Vec<u8>, AndroidError> {
    if timeout.is_zero() || max_output == 0 {
        return Err(AndroidError::InvalidRequest);
    }
    let deadline = std::time::Instant::now() + timeout;
    // A spawn failure means adb itself could not be started: a missing binary,
    // a non-executable path, or an unusable interpreter. That is an explicit
    // "adb unavailable" condition, never a device result.
    let mut child = command.spawn().map_err(|_| AndroidError::AdbUnavailable)?;
    let stdout = child.stdout.take().ok_or(AndroidError::BackendFailed)?;
    let (sender, receiver) = std::sync::mpsc::channel();
    let reader = std::thread::spawn(move || {
        let mut output = Vec::new();
        let result = stdout
            .take(max_output as u64 + 1)
            .read_to_end(&mut output)
            .map(|_| output);
        let _ = sender.send(result);
    });
    let output = match receiver.recv_timeout(timeout) {
        Ok(Ok(output)) => output,
        Ok(Err(_)) => {
            let _ = child.kill();
            let _ = child.wait();
            let _ = reader.join();
            return Err(AndroidError::BackendFailed);
        }
        Err(_) => {
            let _ = child.kill();
            let _ = child.wait();
            let _ = reader.join();
            return Err(AndroidError::Timeout);
        }
    };
    if output.len() > max_output {
        let _ = child.kill();
        let _ = child.wait();
        let _ = reader.join();
        return Err(AndroidError::InvalidData);
    }
    // stdout EOF does not imply process exit. Bound the final wait as well so a
    // child that closes stdout but remains alive cannot outlive the deadline.
    loop {
        match child.try_wait() {
            Ok(Some(status)) => {
                if !status.success() {
                    return Err(AndroidError::BackendFailed);
                }
                return Ok(output);
            }
            Ok(None) => {
                if std::time::Instant::now() >= deadline {
                    let _ = child.kill();
                    let _ = child.wait();
                    return Err(AndroidError::Timeout);
                }
                std::thread::sleep(
                    Duration::from_millis(5)
                        .min(deadline.saturating_duration_since(std::time::Instant::now())),
                );
            }
            Err(_) => return Err(AndroidError::BackendFailed),
        }
    }
}

fn png_dimensions(bytes: &[u8]) -> Result<(u32, u32), AndroidError> {
    if bytes.len() < 24 || &bytes[..8] != b"\x89PNG\r\n\x1a\n" || &bytes[12..16] != b"IHDR" {
        return Err(AndroidError::InvalidData);
    }
    let width = u32::from_be_bytes([bytes[16], bytes[17], bytes[18], bytes[19]]);
    let height = u32::from_be_bytes([bytes[20], bytes[21], bytes[22], bytes[23]]);
    if width == 0 || height == 0 {
        return Err(AndroidError::InvalidData);
    }
    Ok((width, height))
}

fn valid_lan_endpoint(value: &str) -> bool {
    let Some((host, port)) = value.rsplit_once(':') else {
        return false;
    };
    !host.is_empty()
        && host.len() <= 255
        && port.parse::<u16>().is_ok_and(|port| port != 0)
        && value.bytes().all(|byte| {
            byte.is_ascii_alphanumeric() || matches!(byte, b'.' | b':' | b'-' | b'[' | b']')
        })
}

fn valid_key_name(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= 64
        && value
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || byte == b'_')
}

fn shell_quote(value: &str) -> String {
    format!("'{}'", value.replace('\'', "'\\''"))
}

fn parse_ui_xml(xml: &str) -> Result<Vec<UiNode>, AndroidError> {
    let mut nodes = Vec::new();
    for (index, tag) in xml.match_indices("<node").enumerate() {
        if nodes.len() >= MAX_UI_NODES {
            return Err(AndroidError::UiTreeTooLarge);
        }
        let start = tag.0 + tag.1.len();
        let Some(relative_end) = xml[start..].find('>') else {
            return Err(AndroidError::InvalidData);
        };
        let end = start + relative_end;
        let attributes = &xml[start..end];
        let role = xml_attribute(attributes, "class")
            .or_else(|| xml_attribute(attributes, "content-desc"))
            .unwrap_or_else(|| "node".into());
        let text = xml_attribute(attributes, "text").filter(|value| !value.is_empty());
        let bounds = xml_attribute(attributes, "bounds")
            .and_then(|value| parse_bounds(&value))
            .unwrap_or([0, 0, 0, 0]);
        nodes.push(UiNode {
            node_id: format!("node-{index}"),
            role,
            bounds,
            text,
            clickable: xml_attribute(attributes, "clickable").as_deref() == Some("true"),
            enabled: xml_attribute(attributes, "enabled").as_deref() != Some("false"),
        });
    }
    Ok(nodes)
}

fn xml_attribute(tag: &str, name: &str) -> Option<String> {
    let needle = format!("{name}=\"");
    let start = tag.find(&needle)? + needle.len();
    let end = start + tag[start..].find('"')?;
    Some(decode_xml_entities(&tag[start..end]))
}

fn decode_xml_entities(value: &str) -> String {
    value
        .replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&quot;", "\"")
        .replace("&apos;", "'")
        .replace("&amp;", "&")
}

fn parse_bounds(value: &str) -> Option<[u32; 4]> {
    let value = value.strip_prefix('[')?.strip_suffix(']')?;
    let (left_top, right_bottom) = value.split_once("][")?;
    let parse_pair = |pair: &str| {
        let (left, right) = pair.split_once(',')?;
        Some((left.parse::<u32>().ok()?, right.parse::<u32>().ok()?))
    };
    let (left, top) = parse_pair(left_top)?;
    let (right, bottom) = parse_pair(right_bottom)?;
    Some([left, top, right, bottom])
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn png_parser_rejects_truncated_or_non_png_data() {
        assert_eq!(png_dimensions(b"not a png"), Err(AndroidError::InvalidData));
        let mut png = b"\x89PNG\r\n\x1a\n".to_vec();
        png.extend_from_slice(&[0, 0, 0, 13]);
        png.extend_from_slice(b"IHDR");
        png.extend_from_slice(&[0, 0, 0, 2, 0, 0, 0, 3]);
        assert_eq!(png_dimensions(&png), Ok((2, 3)));
    }

    #[test]
    fn ui_parser_is_bounded_and_decodes_text() {
        // The uiautomator dump writes node bounds as `[left,top][right,bottom]`.
        let xml = r#"<hierarchy><node class="android.widget.TextView" text="a &amp; b" clickable="true" enabled="true" bounds="[1,2][3,4]" /></hierarchy>"#;
        let nodes = parse_ui_xml(xml).unwrap();
        assert_eq!(nodes.len(), 1);
        assert_eq!(nodes[0].text.as_deref(), Some("a & b"));
        assert_eq!(nodes[0].bounds, [1, 2, 3, 4]);
    }

    #[test]
    fn shell_quoting_does_not_allow_command_breakout() {
        assert_eq!(shell_quote("abc"), "'abc'");
        assert_eq!(shell_quote("a'; rm -rf /;'"), "'a'\\''; rm -rf /;'\\'''");
    }

    #[test]
    fn lan_endpoints_are_strict() {
        assert!(valid_lan_endpoint("127.0.0.1:5555"));
        assert!(valid_lan_endpoint("[::1]:5555"));
        assert!(!valid_lan_endpoint("127.0.0.1"));
        assert!(!valid_lan_endpoint("host:0"));
        assert!(!valid_lan_endpoint("host:5555;rm"));
    }

    #[test]
    fn device_list_parsing_maps_unauthorized_to_pairing_required() {
        // Synthetic serials: no real device identifier is persisted here. This
        // is the exact shape `adb devices -l` produces for the USB prompt.
        let fixture = "List of devices attached\n\
            SYNTHETICDEVICE01     unauthorized usb:1-1 transport_id:1\n\
            SYNTHETICDEVICE02     device usb:1-2 transport_id:2\n";
        let parsed = parse_devices_output(fixture);
        assert_eq!(parsed.len(), 2);
        assert_eq!(parsed[0].serial, "SYNTHETICDEVICE01");
        assert!(!parsed[0].online);
        assert_eq!(parsed[0].trust, TrustState::PairingRequired);
        assert_eq!(parsed[0].transport, TransportKind::UsbAdb);
        assert!(parsed[1].online);
        assert_eq!(parsed[1].trust, TrustState::Trusted);
    }

    #[test]
    fn device_list_parsing_is_empty_for_header_only_and_classifies_lan_serials() {
        assert!(parse_devices_output("List of devices attached\n").is_empty());
        let parsed = parse_devices_output("List of devices attached\n192.0.2.10:5555 device\n");
        assert_eq!(parsed.len(), 1);
        assert_eq!(parsed[0].transport, TransportKind::LanAdb);
    }
}
