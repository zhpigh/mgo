//! Real HarmonyOS transport over the HarmonyOS Device Connector (`hdc`).
//!
//! Only public `hdc` command behavior is used: `list targets -v`, `tconn`,
//! `shell`, and `file recv`. No third-party protocol source, mirror window, or
//! host input mechanism is involved.
//!
//! Every connector call is a child process. Each one is bounded by the
//! caller's timeout, captures stdout and stderr with a hard byte limit, and
//! inspects the exit status. A non-zero exit, the documented `[Fail]` marker,
//! oversized output, or unparsable output is mapped to a specific
//! [`HdcError`]/[`ControlError`]; nothing here is a silent no-op.
//!
//! The device authorization handshake is the documented hdc USB-debugging
//! authorization state. This transport only *reads* that state; it never
//! requests, grants, or modifies a permission on a device. `cancel_and_confirm`
//! has no documented device-side cancellation primitive and therefore refuses
//! with [`ControlError::BackendUnavailable`] rather than claiming a
//! cancellation it did not perform.

use crate::{DiscoveredDevice, HarmonyTransport, ObservationFrame, ProtocolVersion};
use mgo_core::{Action, ControlError};
use std::{
    ffi::OsString,
    fmt, fs,
    io::{self, Read},
    path::{Path, PathBuf},
    process::{Child, Command, Stdio},
    sync::mpsc,
    time::{Duration, Instant},
};

/// Lowest device API level that documents the `uinput`, `snapshot_display` and
/// `param` shell primitives used here. The Node API `@ohos.multimodalInput`
/// key-code table this transport maps to is also first available at API 9.
pub const MIN_HARMONY_API_LEVEL: u32 = 9;

/// Bound for `hdc list targets -v`.
pub const MAX_TARGET_LIST_BYTES: usize = 1024 * 1024;
/// Bound for a normal connector command (probe, input, snapshot, cleanup).
pub const MAX_COMMAND_OUTPUT_BYTES: usize = 64 * 1024;
/// Bound for the connector's stderr on every call.
pub const MAX_STDERR_BYTES: usize = 64 * 1024;
/// Bound for one observation frame.
pub const MAX_OBSERVATION_BYTES: usize = 8 * 1024 * 1024;
/// Bound for one injected text payload, before shell quoting.
pub const MAX_TEXT_BYTES: usize = 65_536;
/// Documented smooth/move time for a touch swipe, in milliseconds.
pub const SWIPE_SMOOTH_MS: u32 = 500;
/// Device-side scratch directory documented for `snapshot_display`.
pub const DEVICE_TMP_DIR: &str = "/data/local/tmp";

/// Environment variable that may name a specific connector binary.
pub const HDC_PATH_ENV: &str = "MGO_HDC_PATH";

/// A specific, honest failure at the HarmonyOS connector boundary.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HdcError {
    /// The connector binary could not be resolved or started.
    ToolUnavailable,
    /// The requested target is not in the connector's current device list.
    TargetMissing,
    /// The connector reports the target as `Unauthorized`.
    PermissionRequired,
    /// The platform operation is not available from the documented connector.
    Unsupported,
    /// The action names a key outside the documented key-code table.
    UnsupportedKey,
    /// The caller supplied an invalid request value.
    InvalidRequest,
    /// The connector did not finish inside the caller's timeout.
    Timeout,
    /// stdout or stderr exceeded its bounded read limit.
    OutputTooLarge,
    /// The connector exited non-zero.
    NonZeroExit(i32),
    /// The connector printed the documented `[Fail]` marker.
    FailureMarker,
    /// The connector returned output this transport cannot interpret.
    UnparsableOutput,
    /// A local process or filesystem operation failed.
    Io,
}

impl fmt::Display for HdcError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::ToolUnavailable => formatter.write_str("hdc executable is unavailable"),
            Self::TargetMissing => formatter.write_str("hdc target is not present"),
            Self::PermissionRequired => {
                formatter.write_str("hdc device authorization has not been granted")
            }
            Self::Unsupported => {
                formatter.write_str("hdc transport does not support the operation")
            }
            Self::UnsupportedKey => formatter.write_str("hdc transport does not know the key name"),
            Self::InvalidRequest => formatter.write_str("invalid hdc transport request"),
            Self::Timeout => formatter.write_str("hdc command timed out"),
            Self::OutputTooLarge => formatter.write_str("hdc command output exceeded its bound"),
            Self::NonZeroExit(code) => write!(formatter, "hdc command exited with status {code}"),
            Self::FailureMarker => formatter.write_str("hdc command reported [Fail]"),
            Self::UnparsableOutput => formatter.write_str("hdc command output could not be parsed"),
            Self::Io => formatter.write_str("local hdc process or filesystem operation failed"),
        }
    }
}

impl std::error::Error for HdcError {}

impl From<HdcError> for ControlError {
    fn from(value: HdcError) -> Self {
        match value {
            HdcError::ToolUnavailable | HdcError::PermissionRequired | HdcError::Unsupported => {
                Self::BackendUnavailable
            }
            HdcError::TargetMissing => Self::Disconnected,
            HdcError::UnsupportedKey | HdcError::InvalidRequest => Self::InvalidAction,
            HdcError::Timeout => Self::Timeout,
            HdcError::OutputTooLarge
            | HdcError::NonZeroExit(_)
            | HdcError::FailureMarker
            | HdcError::UnparsableOutput
            | HdcError::Io => Self::BackendFailed,
        }
    }
}

/// Injectable resolution of the connector binary.
///
/// Production names a binary explicitly or uses [`EnvironmentHdcPath`];
/// deterministic tests point at a local fake connector binary. Resolution is
/// separate from execution so a caller can select a connector without this
/// module ever consulting a shell.
pub trait HdcPathResolver: Send + Sync {
    fn resolve(&self) -> Result<PathBuf, HdcError>;
}

/// Resolve `MGO_HDC_PATH` when set, otherwise the `hdc` on `PATH`.
#[derive(Debug, Clone, Copy, Default)]
pub struct EnvironmentHdcPath;

impl HdcPathResolver for EnvironmentHdcPath {
    fn resolve(&self) -> Result<PathBuf, HdcError> {
        match std::env::var_os(HDC_PATH_ENV) {
            Some(path) if !path.is_empty() => Ok(PathBuf::from(path)),
            _ => Ok(PathBuf::from("hdc")),
        }
    }
}

/// Resolve one exact connector binary.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FixedHdcPath {
    path: PathBuf,
}

impl FixedHdcPath {
    pub fn new(path: impl Into<PathBuf>) -> Self {
        Self { path: path.into() }
    }
}

impl HdcPathResolver for FixedHdcPath {
    fn resolve(&self) -> Result<PathBuf, HdcError> {
        if self.path.as_os_str().is_empty() {
            Err(HdcError::ToolUnavailable)
        } else {
            Ok(self.path.clone())
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum TargetStatus {
    Connected,
    Ready,
    Offline,
    Unauthorized,
    Unknown,
}

impl TargetStatus {
    fn parse(value: &str) -> Option<Self> {
        match value.to_ascii_lowercase().as_str() {
            "connected" => Some(Self::Connected),
            "ready" => Some(Self::Ready),
            "offline" => Some(Self::Offline),
            "unauthorized" => Some(Self::Unauthorized),
            "unknown" => Some(Self::Unknown),
            _ => None,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct HdcTarget {
    connect_key: String,
    transport: String,
    device_name: String,
    status: TargetStatus,
}

impl HdcTarget {
    fn display_name(&self) -> String {
        if self.device_name.is_empty() {
            "HarmonyOS device".to_string()
        } else {
            self.device_name.clone()
        }
    }
}

#[derive(Debug, Default)]
struct HdcState {
    next_id: u64,
    /// Opaque local id -> connector connect key. Retained so an id a caller
    /// already holds keeps naming the same physical target.
    connect_keys: std::collections::BTreeMap<String, String>,
    /// Opaque local id -> last observed target record.
    targets: std::collections::BTreeMap<String, HdcTarget>,
    connected_local_id: Option<String>,
}

impl HdcState {
    fn local_id_for(&mut self, connect_key: &str) -> String {
        if let Some((local_id, _)) = self
            .connect_keys
            .iter()
            .find(|(_, value)| value.as_str() == connect_key)
        {
            return local_id.clone();
        }
        self.next_id = self.next_id.saturating_add(1);
        let local_id = format!("harmony-{}", self.next_id);
        self.connect_keys
            .insert(local_id.clone(), connect_key.to_string());
        local_id
    }

    fn connected_key(&self) -> Result<String, ControlError> {
        self.connected_local_id
            .as_ref()
            .and_then(|local_id| self.connect_keys.get(local_id))
            .cloned()
            .ok_or(ControlError::Disconnected)
    }

    fn connected_transport(&self) -> Option<String> {
        self.connected_local_id
            .as_ref()
            .and_then(|local_id| self.targets.get(local_id))
            .map(|target| target.transport.clone())
    }
}

/// Real HarmonyOS transport backed by the documented `hdc` command line.
///
/// One instance owns one connector session. It contains no claim, session,
/// lease, fence, idempotency or audit authority; `SessionRuntime` remains the
/// sole authority.
pub struct HdcTransport<R: HdcPathResolver> {
    resolver: R,
    state: HdcState,
    temp_root: PathBuf,
    temp_counter: u64,
}

impl<R: HdcPathResolver> HdcTransport<R> {
    pub fn new(resolver: R) -> Self {
        Self {
            resolver,
            state: HdcState::default(),
            temp_root: std::env::temp_dir(),
            temp_counter: 0,
        }
    }

    /// Redirect the private, per-observation scratch directory. The directory
    /// must already exist. Tests use this to make the complete command line
    /// reproducible; production keeps the platform temporary directory.
    pub fn with_temp_root(mut self, root: impl Into<PathBuf>) -> Self {
        self.temp_root = root.into();
        self
    }

    fn list_targets(&self, timeout: Duration) -> Result<Vec<HdcTarget>, HdcError> {
        let output = self.run_command(
            &[
                OsString::from("list"),
                OsString::from("targets"),
                OsString::from("-v"),
            ],
            timeout,
            MAX_TARGET_LIST_BYTES,
        )?;
        ensure_success(&output)?;
        parse_targets(&output.stdout)
    }

    fn current_target(&self, connect_key: &str, timeout: Duration) -> Result<HdcTarget, HdcError> {
        self.list_targets(timeout)?
            .into_iter()
            .find(|target| target.connect_key == connect_key)
            .ok_or(HdcError::TargetMissing)
    }

    fn read_api_level(&self, connect_key: &str, timeout: Duration) -> Result<u32, HdcError> {
        let output = self.run_command(
            &target_shell_args(connect_key, "param get const.ohos.apiversion"),
            timeout,
            MAX_COMMAND_OUTPUT_BYTES,
        )?;
        ensure_success(&output)?;
        parse_api_level(&output.stdout)
    }

    /// Run one connector child process with an enforced deadline and bounded
    /// stdout/stderr. The child is killed when the deadline expires.
    fn run_command(
        &self,
        args: &[OsString],
        timeout: Duration,
        max_output: usize,
    ) -> Result<CommandOutput, HdcError> {
        if timeout.is_zero() || max_output == 0 {
            return Err(HdcError::InvalidRequest);
        }
        let executable = self.resolver.resolve()?;
        let mut command = Command::new(executable);
        command
            .args(args)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        let deadline = Instant::now() + timeout;
        let mut child = command.spawn().map_err(|error| match error.kind() {
            io::ErrorKind::NotFound | io::ErrorKind::PermissionDenied => HdcError::ToolUnavailable,
            _ => HdcError::Io,
        })?;
        let Some(stdout) = child.stdout.take() else {
            terminate(&mut child);
            return Err(HdcError::Io);
        };
        let Some(stderr) = child.stderr.take() else {
            terminate(&mut child);
            return Err(HdcError::Io);
        };
        let stdout = spawn_bounded_reader(stdout, max_output);
        let stderr = spawn_bounded_reader(stderr, MAX_STDERR_BYTES);
        let mut stdout_result: Option<io::Result<Vec<u8>>> = None;
        let mut stderr_result: Option<io::Result<Vec<u8>>> = None;

        let status = loop {
            // A bounded reader that has already hit its limit must stop the
            // child immediately; waiting for a flooding child to exit would
            // turn a proven output-bound violation into a timeout.
            if stdout_result.is_none()
                && let Ok(result) = stdout.try_recv()
            {
                if result.as_ref().is_ok_and(|bytes| bytes.len() > max_output) {
                    terminate(&mut child);
                    return Err(HdcError::OutputTooLarge);
                }
                stdout_result = Some(result);
            }
            if stderr_result.is_none()
                && let Ok(result) = stderr.try_recv()
            {
                if result
                    .as_ref()
                    .is_ok_and(|bytes| bytes.len() > MAX_STDERR_BYTES)
                {
                    terminate(&mut child);
                    return Err(HdcError::OutputTooLarge);
                }
                stderr_result = Some(result);
            }
            match child.try_wait() {
                Ok(Some(status)) => break status,
                Ok(None) => {
                    let now = Instant::now();
                    if now >= deadline {
                        terminate(&mut child);
                        return Err(HdcError::Timeout);
                    }
                    std::thread::sleep(
                        Duration::from_millis(2).min(deadline.saturating_duration_since(now)),
                    );
                }
                Err(_) => {
                    terminate(&mut child);
                    return Err(HdcError::Io);
                }
            }
        };

        let stdout = match stdout_result {
            Some(Ok(bytes)) => bytes,
            Some(Err(_)) => return Err(HdcError::Io),
            None => receive_bounded(stdout, deadline)?,
        };
        let stderr = match stderr_result {
            Some(Ok(bytes)) => bytes,
            Some(Err(_)) => return Err(HdcError::Io),
            None => receive_bounded(stderr, deadline)?,
        };
        if stdout.len() > max_output || stderr.len() > MAX_STDERR_BYTES {
            return Err(HdcError::OutputTooLarge);
        }
        Ok(CommandOutput {
            status,
            stdout,
            stderr,
        })
    }
}

impl HdcTransport<EnvironmentHdcPath> {
    /// Construct the production transport, resolving `hdc` from `MGO_HDC_PATH`
    /// or `PATH`.
    pub fn from_environment() -> Self {
        Self::new(EnvironmentHdcPath)
    }
}

impl<R: HdcPathResolver> HarmonyTransport for HdcTransport<R> {
    fn discover(&mut self, timeout: Duration) -> Result<Vec<DiscoveredDevice>, ControlError> {
        crate::validate_timeout(timeout)?;
        let targets = self.list_targets(timeout)?;
        let mut devices = Vec::with_capacity(targets.len());
        for target in targets {
            let local_id = self.state.local_id_for(&target.connect_key);
            let device = DiscoveredDevice {
                local_id: local_id.clone(),
                display_name: target.display_name(),
                transport: target.transport.clone(),
            };
            self.state.targets.insert(local_id, target);
            devices.push(device);
        }
        devices.sort_by(|left, right| left.local_id.cmp(&right.local_id));
        Ok(devices)
    }

    fn connect(
        &mut self,
        device: &DiscoveredDevice,
        timeout: Duration,
    ) -> Result<ProtocolVersion, ControlError> {
        crate::validate_timeout(timeout)?;
        let deadline = Instant::now() + timeout;
        let target = self
            .state
            .targets
            .get(&device.local_id)
            .cloned()
            .ok_or(ControlError::InvalidAction)?;

        match target.transport.as_str() {
            "tcp" => {
                if !valid_network_endpoint(&target.connect_key) {
                    return Err(HdcError::InvalidRequest.into());
                }
                let output = self.run_command(
                    &[
                        OsString::from("tconn"),
                        OsString::from(target.connect_key.as_str()),
                    ],
                    remaining(deadline)?,
                    MAX_COMMAND_OUTPUT_BYTES,
                )?;
                ensure_success(&output)?;
            }
            "usb" => {}
            _ => return Err(HdcError::Unsupported.into()),
        }

        let current = self.current_target(&target.connect_key, remaining(deadline)?)?;
        match current.status {
            TargetStatus::Connected | TargetStatus::Ready => {}
            TargetStatus::Unauthorized => return Err(HdcError::PermissionRequired.into()),
            TargetStatus::Offline | TargetStatus::Unknown => {
                return Err(HdcError::TargetMissing.into());
            }
        }

        // The connector has no versioned protocol handshake of its own. Read
        // the documented device API level and refuse an image too old to
        // provide the documented input/observation primitives.
        let api_level = self.read_api_level(&target.connect_key, remaining(deadline)?)?;
        if api_level < MIN_HARMONY_API_LEVEL {
            return Err(HdcError::Unsupported.into());
        }
        self.state.targets.insert(device.local_id.clone(), current);
        self.state.connected_local_id = Some(device.local_id.clone());
        Ok(ProtocolVersion::CURRENT)
    }

    fn request_permission(&mut self, timeout: Duration) -> Result<(), ControlError> {
        crate::validate_timeout(timeout)?;
        let connect_key = self.state.connected_key()?;
        let target = self.current_target(&connect_key, timeout)?;
        match target.status {
            TargetStatus::Connected | TargetStatus::Ready => Ok(()),
            TargetStatus::Unauthorized => Err(HdcError::PermissionRequired.into()),
            TargetStatus::Offline | TargetStatus::Unknown => Err(HdcError::TargetMissing.into()),
        }
    }

    fn observe(
        &mut self,
        generation: u64,
        sequence: u64,
        timeout: Duration,
    ) -> Result<ObservationFrame, ControlError> {
        crate::validate_timeout(timeout)?;
        let deadline = Instant::now() + timeout;
        let connect_key = self.state.connected_key()?;
        let remote = format!("{DEVICE_TMP_DIR}/mgo-observe-{generation}-{sequence}.jpeg");
        let snapshot = format!("snapshot_display -f {remote}");
        let output = self.run_command(
            &target_shell_args(&connect_key, &snapshot),
            remaining(deadline)?,
            MAX_COMMAND_OUTPUT_BYTES,
        )?;
        ensure_success(&output)?;

        self.temp_counter = self.temp_counter.saturating_add(1);
        let directory = format!(
            "mgo-harmony-observe-{generation}-{sequence}-{}-{}",
            std::process::id(),
            self.temp_counter
        );
        let scratch = PrivateTempDir::create(&self.temp_root, &directory)?;
        let local = scratch.file();

        let received = self
            .run_command(
                &file_recv_args(&connect_key, &remote, &local),
                remaining(deadline)?,
                MAX_COMMAND_OUTPUT_BYTES,
            )
            .and_then(|output| {
                ensure_success(&output)?;
                read_bounded_file(&local, MAX_OBSERVATION_BYTES)
            })
            .and_then(|bytes| {
                validate_jpeg(&bytes)?;
                Ok(bytes)
            });

        // Device-side cleanup is best-effort: its outcome never turns a
        // valid frame into a failure, and its failure is never reported as a
        // successful cleanup.
        let _ = self
            .run_command(
                &target_shell_args(&connect_key, &format!("rm -f {remote}")),
                remaining(deadline).unwrap_or(Duration::from_millis(1)),
                MAX_COMMAND_OUTPUT_BYTES,
            )
            .and_then(|output| ensure_success(&output));

        let bytes = received?;
        Ok(ObservationFrame {
            generation,
            sequence,
            media_type: "image/jpeg".to_string(),
            bytes,
        })
    }

    fn input(&mut self, action: &Action, timeout: Duration) -> Result<(), ControlError> {
        crate::validate_timeout(timeout)?;
        let connect_key = self.state.connected_key()?;
        let script = input_script(action)?;
        let output = self.run_command(
            &target_shell_args(&connect_key, &script),
            timeout,
            MAX_COMMAND_OUTPUT_BYTES,
        )?;
        ensure_success(&output)?;
        Ok(())
    }

    fn cancel_and_confirm(&mut self, _fence: u64, timeout: Duration) -> Result<(), ControlError> {
        crate::validate_timeout(timeout)?;
        // `uinput` has no documented device-side primitive that cancels input
        // already accepted by the device. Refusing is truthful; claiming a
        // cancellation would be worse than failing.
        Err(ControlError::BackendUnavailable)
    }

    fn close(&mut self, timeout: Duration) {
        let transport = self.state.connected_transport();
        if transport.as_deref() == Some("tcp")
            && let Ok(connect_key) = self.state.connected_key()
        {
            let bounded = if timeout.is_zero() || timeout > crate::MAX_TRANSPORT_TIMEOUT {
                Duration::from_secs(5)
            } else {
                timeout
            };
            let _ = self
                .run_command(
                    &[
                        OsString::from("tconn"),
                        OsString::from(connect_key),
                        OsString::from("-remove"),
                    ],
                    bounded,
                    MAX_COMMAND_OUTPUT_BYTES,
                )
                .and_then(|output| ensure_success(&output));
        }
        self.state.connected_local_id = None;
    }
}

struct CommandOutput {
    status: std::process::ExitStatus,
    stdout: Vec<u8>,
    stderr: Vec<u8>,
}

fn ensure_success(output: &CommandOutput) -> Result<(), HdcError> {
    if !output.status.success() {
        return Err(HdcError::NonZeroExit(output.status.code().unwrap_or(-1)));
    }
    let failure_marker = |bytes: &[u8]| {
        let text = String::from_utf8_lossy(bytes);
        text.lines()
            .any(|line| line.trim_start().starts_with("[Fail]"))
    };
    if failure_marker(&output.stdout) || failure_marker(&output.stderr) {
        return Err(HdcError::FailureMarker);
    }
    Ok(())
}

fn parse_targets(bytes: &[u8]) -> Result<Vec<HdcTarget>, HdcError> {
    let text = std::str::from_utf8(bytes).map_err(|_| HdcError::UnparsableOutput)?;
    let mut targets = Vec::new();
    for line in text.lines() {
        let line = line.trim();
        if line.is_empty() || line == "[Empty]" || line.starts_with("[Info]") {
            continue;
        }
        if line.starts_with("[Fail]") {
            return Err(HdcError::FailureMarker);
        }
        let mut fields = line.split_whitespace();
        let connect_key = fields.next().ok_or(HdcError::UnparsableOutput)?;
        let connection = fields.next().ok_or(HdcError::UnparsableOutput)?;
        let status = fields.next().ok_or(HdcError::UnparsableOutput)?;
        if connect_key.is_empty() || connect_key.len() > 255 {
            return Err(HdcError::UnparsableOutput);
        }
        let transport = match connection.to_ascii_lowercase().as_str() {
            "usb" => "usb".to_string(),
            "tcp" => "tcp".to_string(),
            _ => return Err(HdcError::UnparsableOutput),
        };
        let status = TargetStatus::parse(status).ok_or(HdcError::UnparsableOutput)?;
        let device_name = fields
            .next()
            .filter(|name| name.len() <= 128 && !name.chars().any(char::is_control))
            .unwrap_or("")
            .to_string();
        targets.push(HdcTarget {
            connect_key: connect_key.to_string(),
            transport,
            device_name,
            status,
        });
    }
    Ok(targets)
}

fn parse_api_level(bytes: &[u8]) -> Result<u32, HdcError> {
    let text = std::str::from_utf8(bytes).map_err(|_| HdcError::UnparsableOutput)?;
    let value = text
        .lines()
        .map(str::trim)
        .rfind(|line| !line.is_empty() && !line.starts_with('['))
        .ok_or(HdcError::UnparsableOutput)?;
    value.parse::<u32>().map_err(|_| HdcError::UnparsableOutput)
}

fn valid_network_endpoint(value: &str) -> bool {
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

fn target_shell_args(connect_key: &str, script: &str) -> Vec<OsString> {
    vec![
        OsString::from("-t"),
        OsString::from(connect_key),
        OsString::from("shell"),
        OsString::from(script),
    ]
}

fn file_recv_args(connect_key: &str, remote: &str, local: &Path) -> Vec<OsString> {
    vec![
        OsString::from("-t"),
        OsString::from(connect_key),
        OsString::from("file"),
        OsString::from("recv"),
        OsString::from(remote),
        local.as_os_str().to_owned(),
    ]
}

/// Build the documented `uinput` command for one action.
///
/// `uinput` accepts touch down/up, touch move, keyboard text and numeric
/// OpenHarmony key codes. A named key outside the documented key-code table is
/// refused instead of being guessed.
pub fn input_script(action: &Action) -> Result<String, HdcError> {
    match action {
        Action::Tap { x, y } => Ok(format!("uinput -T -d {x} {y} -u {x} {y}")),
        Action::Swipe { x1, y1, x2, y2 } => Ok(format!(
            "uinput -T -m {x1} {y1} {x2} {y2} {SWIPE_SMOOTH_MS}"
        )),
        Action::InputText { text } => {
            if text.len() > MAX_TEXT_BYTES || text.contains('\0') {
                return Err(HdcError::InvalidRequest);
            }
            Ok(format!("uinput -K -t {}", shell_quote(text)))
        }
        Action::PressKey { key } => {
            let code = key_code(key).ok_or(HdcError::UnsupportedKey)?;
            Ok(format!("uinput -K -d {code} -u {code}"))
        }
    }
}

/// Map a named key to the documented OpenHarmony multimodal key code.
///
/// The table is intentionally explicit: only names whose documented numeric
/// value is known are accepted, plus a raw decimal code. Anything else is
/// refused rather than translated by guesswork.
pub fn key_code(key: &str) -> Option<u32> {
    let name = key.trim().to_ascii_lowercase();
    if name.is_empty() || name.len() > 64 {
        return None;
    }
    let named = match name.as_str() {
        "home" => 1,
        "back" => 2,
        "volume_up" => 16,
        "volume_down" => 17,
        "power" => 18,
        "up" | "dpad_up" => 2012,
        "down" | "dpad_down" => 2013,
        "left" | "dpad_left" => 2014,
        "right" | "dpad_right" => 2015,
        "center" | "select" => 2016,
        "tab" => 2049,
        "space" => 2050,
        "enter" | "return" => 2054,
        "backspace" | "delete" => 2055,
        "escape" | "esc" => 2070,
        "forward_delete" => 2071,
        _ => {
            if name.len() == 1 {
                let character = name.chars().next()?;
                if character.is_ascii_digit() {
                    return Some(2000 + character as u32 - '0' as u32);
                }
                if character.is_ascii_lowercase() {
                    return Some(2017 + character as u32 - 'a' as u32);
                }
            }
            if !name.bytes().all(|byte| byte.is_ascii_digit()) {
                return None;
            }
            let code = name.parse::<u32>().ok()?;
            return (1..=999_999).contains(&code).then_some(code);
        }
    };
    Some(named)
}

fn shell_quote(value: &str) -> String {
    format!("'{}'", value.replace('\'', "'\\''"))
}

fn validate_jpeg(bytes: &[u8]) -> Result<(), HdcError> {
    if bytes.len() >= 3 && bytes[0] == 0xFF && bytes[1] == 0xD8 && bytes[2] == 0xFF {
        Ok(())
    } else {
        Err(HdcError::UnparsableOutput)
    }
}

fn read_bounded_file(path: &Path, max: usize) -> Result<Vec<u8>, HdcError> {
    let metadata = fs::metadata(path).map_err(|_| HdcError::Io)?;
    if !metadata.is_file() {
        return Err(HdcError::Io);
    }
    if metadata.len() > max as u64 {
        return Err(HdcError::OutputTooLarge);
    }
    let file = fs::File::open(path).map_err(|_| HdcError::Io)?;
    let mut bytes = Vec::new();
    file.take(max as u64 + 1)
        .read_to_end(&mut bytes)
        .map_err(|_| HdcError::Io)?;
    if bytes.len() > max {
        return Err(HdcError::OutputTooLarge);
    }
    Ok(bytes)
}

fn remaining(deadline: Instant) -> Result<Duration, HdcError> {
    let left = deadline.saturating_duration_since(Instant::now());
    if left.is_zero() {
        Err(HdcError::Timeout)
    } else {
        Ok(left)
    }
}

fn terminate(child: &mut Child) {
    let _ = child.kill();
    let _ = child.wait();
}

fn spawn_bounded_reader<R>(reader: R, limit: usize) -> mpsc::Receiver<io::Result<Vec<u8>>>
where
    R: Read + Send + 'static,
{
    let (sender, receiver) = mpsc::channel();
    std::thread::spawn(move || {
        let mut bytes = Vec::new();
        // Read one byte past the bound so the caller can distinguish "at the
        // limit" from "over the limit".
        let result = reader
            .take(limit.saturating_add(1) as u64)
            .read_to_end(&mut bytes)
            .map(|_| bytes);
        let _ = sender.send(result);
    });
    receiver
}

fn receive_bounded(
    receiver: mpsc::Receiver<io::Result<Vec<u8>>>,
    deadline: Instant,
) -> Result<Vec<u8>, HdcError> {
    let left = deadline.saturating_duration_since(Instant::now());
    let wait = if left.is_zero() {
        Duration::from_millis(1)
    } else {
        left
    };
    match receiver.recv_timeout(wait) {
        Ok(Ok(bytes)) => Ok(bytes),
        Ok(Err(_)) | Err(mpsc::RecvTimeoutError::Disconnected) => Err(HdcError::Io),
        Err(mpsc::RecvTimeoutError::Timeout) => Err(HdcError::Timeout),
    }
}

/// Private scratch directory for one observation capture.
///
/// The directory is created with owner-only permissions on Unix and removed on
/// drop. The frame bytes are read with a hard bound and are never logged.
struct PrivateTempDir {
    path: PathBuf,
}

impl PrivateTempDir {
    fn create(root: &Path, name: &str) -> Result<Self, HdcError> {
        for attempt in 0..16u32 {
            let candidate = if attempt == 0 {
                root.join(name)
            } else {
                root.join(format!("{name}-{attempt}"))
            };
            // The `mut` is only needed by the Unix-only `mode` call below. On
            // a non-Unix target the binding would be an unused `mut` and fail
            // a `-D warnings` clippy run, so the mutability is declared per
            // target rather than unconditionally.
            #[cfg(unix)]
            let mut builder = fs::DirBuilder::new();
            #[cfg(not(unix))]
            let builder = fs::DirBuilder::new();
            #[cfg(unix)]
            {
                use std::os::unix::fs::DirBuilderExt;
                builder.mode(0o700);
            }
            match builder.create(&candidate) {
                Ok(()) => return Ok(Self { path: candidate }),
                Err(error) if error.kind() == io::ErrorKind::AlreadyExists => continue,
                Err(_) => return Err(HdcError::Io),
            }
        }
        Err(HdcError::Io)
    }

    fn file(&self) -> PathBuf {
        self.path.join("frame.jpeg")
    }
}

impl Drop for PrivateTempDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.path);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_the_documented_verbose_target_list() {
        let output = b"connect-key1   USB   Connected   localhost   hdc\n\
127.0.0.1:5555 TCP   Offline     localhost   hdc\n\
connect-key2   USB   Unauthorized\n";
        let targets = parse_targets(output).unwrap();
        assert_eq!(targets.len(), 3);
        assert_eq!(targets[0].connect_key, "connect-key1");
        assert_eq!(targets[0].transport, "usb");
        assert_eq!(targets[0].status, TargetStatus::Connected);
        assert_eq!(targets[1].transport, "tcp");
        assert_eq!(targets[1].status, TargetStatus::Offline);
        assert_eq!(targets[2].status, TargetStatus::Unauthorized);
    }

    #[test]
    fn empty_discovery_is_not_an_error_but_garbage_is() {
        assert!(parse_targets(b"[Empty]\n").unwrap().is_empty());
        assert_eq!(parse_targets(b"garbage\n"), Err(HdcError::UnparsableOutput));
        let sanitized = parse_targets(b"key USB Connected bad\x01name\n").unwrap();
        assert_eq!(sanitized[0].display_name(), "HarmonyOS device");
    }

    #[test]
    fn api_level_parser_ignores_connector_info_lines() {
        assert_eq!(parse_api_level(b"17\n").unwrap(), 17);
        assert_eq!(parse_api_level(b"[Info]some log\n12\r\n").unwrap(), 12);
        assert_eq!(parse_api_level(b""), Err(HdcError::UnparsableOutput));
        assert_eq!(
            parse_api_level(b"not-a-number"),
            Err(HdcError::UnparsableOutput)
        );
    }

    #[test]
    fn every_supported_action_uses_the_documented_uinput_form() {
        assert_eq!(
            input_script(&Action::Tap { x: 3, y: 4 }).unwrap(),
            "uinput -T -d 3 4 -u 3 4"
        );
        assert_eq!(
            input_script(&Action::Swipe {
                x1: 1,
                y1: 2,
                x2: 3,
                y2: 4
            })
            .unwrap(),
            "uinput -T -m 1 2 3 4 500"
        );
        assert_eq!(
            input_script(&Action::InputText {
                text: "hello world".into()
            })
            .unwrap(),
            "uinput -K -t 'hello world'"
        );
        assert_eq!(
            input_script(&Action::PressKey {
                key: "enter".into()
            })
            .unwrap(),
            "uinput -K -d 2054 -u 2054"
        );
    }

    #[test]
    fn text_quoting_cannot_break_out_of_the_device_shell() {
        assert_eq!(
            input_script(&Action::InputText {
                text: "a'; rm -rf /; '".into()
            })
            .unwrap(),
            "uinput -K -t 'a'\\''; rm -rf /; '\\'''"
        );
        assert_eq!(shell_quote("abc"), "'abc'");
    }

    #[test]
    fn oversized_or_nul_text_is_refused() {
        assert_eq!(
            input_script(&Action::InputText {
                text: "x".repeat(MAX_TEXT_BYTES + 1)
            }),
            Err(HdcError::InvalidRequest)
        );
        assert_eq!(
            input_script(&Action::InputText {
                text: "a\0b".into()
            }),
            Err(HdcError::InvalidRequest)
        );
    }

    #[test]
    fn named_keys_use_the_documented_table_and_unknown_names_are_refused() {
        assert_eq!(key_code("home"), Some(1));
        assert_eq!(key_code("back"), Some(2));
        assert_eq!(key_code("ENTER"), Some(2054));
        assert_eq!(key_code("a"), Some(2017));
        assert_eq!(key_code("9"), Some(2009));
        assert_eq!(key_code("2017"), Some(2017));
        assert_eq!(key_code("not-a-key"), None);
        assert_eq!(key_code("0"), Some(2000));
        assert_eq!(key_code(""), None);
        assert_eq!(
            input_script(&Action::PressKey {
                key: "not-a-key".into()
            }),
            Err(HdcError::UnsupportedKey)
        );
    }

    #[test]
    fn failures_map_to_specific_control_errors() {
        assert_eq!(
            ControlError::from(HdcError::ToolUnavailable),
            ControlError::BackendUnavailable
        );
        assert_eq!(
            ControlError::from(HdcError::TargetMissing),
            ControlError::Disconnected
        );
        assert_eq!(
            ControlError::from(HdcError::PermissionRequired),
            ControlError::BackendUnavailable
        );
        assert_eq!(
            ControlError::from(HdcError::UnsupportedKey),
            ControlError::InvalidAction
        );
        assert_eq!(ControlError::from(HdcError::Timeout), ControlError::Timeout);
        assert_eq!(
            ControlError::from(HdcError::UnparsableOutput),
            ControlError::BackendFailed
        );
        assert_eq!(
            ControlError::from(HdcError::NonZeroExit(7)),
            ControlError::BackendFailed
        );
    }

    #[test]
    fn network_endpoints_are_strict() {
        assert!(valid_network_endpoint("127.0.0.1:5555"));
        assert!(valid_network_endpoint("[::1]:5555"));
        assert!(!valid_network_endpoint("127.0.0.1"));
        assert!(!valid_network_endpoint("host:0"));
        assert!(!valid_network_endpoint("host:5555;rm"));
    }

    #[test]
    fn jpeg_magic_is_validated() {
        assert_eq!(validate_jpeg(&[0xFF, 0xD8, 0xFF, 0xD9]), Ok(()));
        assert_eq!(
            validate_jpeg(b"not a jpeg"),
            Err(HdcError::UnparsableOutput)
        );
        assert_eq!(validate_jpeg(&[]), Err(HdcError::UnparsableOutput));
    }
}
