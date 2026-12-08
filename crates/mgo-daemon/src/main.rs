use mgo_backend_android::{
    AdbAndroidBackend, AndroidAdapter, AndroidError, MockAndroidBackend, MockFailure, TrustState,
    resolve_adb_path,
};
use mgo_core::{Backend, Controller};
use mgo_daemon::phone_api_server::{DEFAULT_PHONE_API_ADDR, PHONE_DEVICE_ID, PhoneApiServer};
use mgo_desktop_host::{DesktopBackendMode, DesktopHost, DesktopPlatform};
use mgo_desktop_runtime::{
    api::{DesktopApiDispatcher, DesktopApiServer},
    desktop_runtime::{
        mock_store::MockDesktopAuthorityStore,
        model::{DesktopAuthorityConfig, DesktopAuthorityStore, UnavailableDesktopAuthorityStore},
        system::{MemoryDesktopAuditSink, SystemDesktopClock},
    },
};
use mgo_protocol::{Request, Response, handle, redact_action};
use std::{
    io::{self, BufRead, BufReader, Write},
    net::{SocketAddr, TcpListener},
    sync::Arc,
    thread,
    time::Duration,
};

const MAX_REQUEST_BYTES: usize = 65_536;
const DEFAULT_DESKTOP_API_ADDR: &str = "127.0.0.1:8790";

/// One controlled launch backend. The only admitted action is `launch_app`.
/// It starts no phone listener of its own; the control plane owns authority.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum LaunchBackend {
    /// A daemon-created, OS-verified launch path. The transport and target
    /// binding are daemon-owned; no caller supplies an executable or grant.
    LocalUsb,
}

impl LaunchBackend {
    fn parse(value: &str) -> Result<Self, String> {
        match value {
            "local-usb" => Ok(Self::LocalUsb),
            _ => Err(format!(
                "unsupported launch backend {value:?}; supported: local-usb"
            )),
        }
    }
}

/// The backend a daemon invocation routes every action to.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum BackendKind {
    /// Deterministic mock contract backend. The default, unchanged behaviour.
    Mock,
    /// Compiled ADB adapter over `AdbTransport`, unverified against real hardware.
    Android,
    /// Desktop direction (Direction A): the shared desktop authority runtime
    /// behind the daemon-local desktop API. It never falls back to a phone or
    /// mock phone target.
    Desktop,
    /// Phone API direction: one hosted-lane `SessionRuntime` behind the
    /// loopback-only phone API listener that serves the eight closed routes the
    /// `--phase1` harness tools speak. It is deterministic and device-free; it
    /// never falls back to a mock authority.
    Phone,
}

impl BackendKind {
    fn parse(value: &str) -> Result<Self, String> {
        match value {
            "mock" => Ok(Self::Mock),
            "android" => Ok(Self::Android),
            "desktop" => Ok(Self::Desktop),
            "phone" => Ok(Self::Phone),
            _ => Err(format!(
                "unsupported backend {value:?}; supported backends are: mock, android, desktop, phone"
            )),
        }
    }

    fn label(self) -> &'static str {
        match self {
            Self::Mock => "mock",
            Self::Android => "android-adb",
            Self::Desktop => "desktop",
            Self::Phone => "phone",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum DesktopPlatformArg {
    MacOs,
    Windows,
    Linux,
}

impl DesktopPlatformArg {
    fn parse(value: &str) -> Result<Self, String> {
        match value {
            "macos" => Ok(Self::MacOs),
            "windows" => Ok(Self::Windows),
            "linux" => Ok(Self::Linux),
            _ => Err(format!(
                "unsupported desktop platform {value:?}; supported platforms are: macos, windows, linux"
            )),
        }
    }

    fn host_default() -> Self {
        if cfg!(target_os = "macos") {
            Self::MacOs
        } else if cfg!(target_os = "windows") {
            Self::Windows
        } else {
            Self::Linux
        }
    }

    fn label(self) -> &'static str {
        match self {
            Self::MacOs => "macos",
            Self::Windows => "windows",
            Self::Linux => "linux",
        }
    }

    fn platform(self) -> DesktopPlatform {
        match self {
            Self::MacOs => DesktopPlatform::MacOs,
            Self::Windows => DesktopPlatform::Windows,
            Self::Linux => DesktopPlatform::Linux,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum DesktopModeArg {
    Mock,
    Native,
}

impl DesktopModeArg {
    fn parse(value: &str) -> Result<Self, String> {
        match value {
            "mock" => Ok(Self::Mock),
            "native" => Ok(Self::Native),
            _ => Err(format!(
                "unsupported desktop mode {value:?}; supported modes are: mock, native"
            )),
        }
    }

    fn mode(self) -> DesktopBackendMode {
        match self {
            Self::Mock => DesktopBackendMode::Mock,
            Self::Native => DesktopBackendMode::Native,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum DesktopStoreArg {
    Memory,
    Unavailable,
}

impl DesktopStoreArg {
    fn parse(value: &str) -> Result<Self, String> {
        match value {
            "memory" => Ok(Self::Memory),
            "unavailable" => Ok(Self::Unavailable),
            _ => Err(format!(
                "unsupported desktop store {value:?}; supported stores are: memory, unavailable"
            )),
        }
    }

    fn label(self) -> &'static str {
        match self {
            Self::Memory => "memory",
            Self::Unavailable => "unavailable",
        }
    }

    fn build(self) -> Result<Arc<dyn DesktopAuthorityStore>, String> {
        match self {
            Self::Memory => Ok(Arc::new(
                MockDesktopAuthorityStore::new(DesktopAuthorityConfig::DEFAULT)
                    .map_err(|error| format!("desktop store init failed: {error:?}"))?,
            )),
            Self::Unavailable => Ok(Arc::new(UnavailableDesktopAuthorityStore)),
        }
    }
}

#[derive(Debug)]
struct Config {
    tcp: Option<String>,
    http: Option<String>,
    stdio: bool,
    backend: BackendKind,
    adb_path: Option<String>,
    failure: MockFailure,
    delay: Duration,
    read_timeout: Duration,
    desktop_platform: DesktopPlatformArg,
    desktop_mode: DesktopModeArg,
    desktop_store: DesktopStoreArg,
    desktop_api: Option<String>,
    desktop_flags_used: bool,
    phone_api: Option<String>,
    launch: Option<LaunchBackend>,
    usb_pin: Option<(String, u64)>,
    adb_sha256: Option<String>,
    adb_version: Option<String>,
}

impl Default for Config {
    fn default() -> Self {
        Self {
            tcp: Some("127.0.0.1:8787".into()),
            http: None,
            stdio: false,
            backend: BackendKind::Mock,
            adb_path: None,
            failure: MockFailure::None,
            delay: Duration::ZERO,
            read_timeout: Duration::from_secs(30),
            desktop_platform: DesktopPlatformArg::host_default(),
            desktop_mode: DesktopModeArg::Mock,
            desktop_store: DesktopStoreArg::Memory,
            desktop_api: None,
            desktop_flags_used: false,
            phone_api: None,
            launch: None,
            usb_pin: None,
            adb_sha256: None,
            adb_version: None,
        }
    }
}

fn loopback_addr(raw: &str) -> Result<SocketAddr, String> {
    let addr: SocketAddr = raw
        .parse()
        .map_err(|_| format!("invalid bind address: {raw}"))?;
    if !addr.ip().is_loopback() {
        return Err("only numeric loopback bind addresses are allowed".into());
    }
    Ok(addr)
}

fn parse_args() -> Result<Option<Config>, String> {
    let mut config = Config::default();
    let mut args = std::env::args().skip(1);
    let mut positional = None;
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--help" | "-h" => {
                println!(
                    "mgo-daemon [127.0.0.1:8787] [--stdio] [--http 127.0.0.1:8788] [--backend mock|android|desktop|phone] [--adb-path PATH] [--adb-sha256 HEX --adb-version VERSION] [--mock-failure none|timeout|disconnect|error] [--mock-delay-ms N] [--read-timeout-ms N]\n\
                     \x20 [--desktop-platform macos|windows|linux] [--desktop-mode mock|native] [--desktop-store memory|unavailable] [--desktop-api 127.0.0.1:8790]\n\
                     \x20 [--phone-api 127.0.0.1:8791] | --backend phone --stdio --launch local-usb --usb-pin SERIAL TRANSPORT_ID\n\n\
                     Backend selection:\n\
                     \x20 --backend mock (default): deterministic mock contract. No ADB, scrcpy,\n\
                     \x20   real-device input, frame stream, or host pointer/keyboard path.\n\
                     \x20 --backend android: the compiled ADB backend over the real AdbTransport.\n\
                     \x20   Implemented against public ADB behavior but unverified against any real\n\
                     \x20   device. It fails closed when adb is unavailable or no authorized device\n\
                     \x20   is attached, and it never falls back to the mock backend.\n\
                     \x20 --backend desktop: the desktop direction. It binds one platform backend to\n\
                     \x20   the single DesktopAuthorityRuntime and serves the daemon-local desktop API\n\
                     \x20   on a loopback listener. It starts no phone controller and never falls back\n\
                     \x20   to a phone or mock-phone target. Defaults: --desktop-platform is the host\n\
                     \x20   OS, --desktop-mode mock, --desktop-store memory, --desktop-api 127.0.0.1:8790.\n\
                     \x20   The memory store is non-durable. Native mode is unverified and fails closed\n\
                     \x20   when the platform gate is missing.\n\
                     \x20 --backend phone: the phone API direction. It binds one deterministic hosted-lane\n\
                     \x20   SessionRuntime to a loopback-only phone API listener serving the eight closed\n\
                     \x20   routes the --phase1 harness tools speak, with the compiled AndroidInputAdapter\n\
                     \x20   over the mock transport. No real device, ADB, credential, or account is used.\n\
                     \x20   It owns no mock fallback authority. Default: --phone-api 127.0.0.1:8791.\n\n\
                     The mock options (--mock-failure, --mock-delay-ms) apply only to\n\
                     --backend mock. --adb-path overrides adb discovery for --backend android, or\n\
                     supplies the explicitly pinned executable for --backend phone USB launch.\n\
                     The --desktop-* options apply only to --backend desktop; --stdio, --http and\n\
                     a positional TCP address are rejected there. --phone-api applies only to\n\
                     --backend phone; phone API mode rejects --stdio, --http and --adb-path,\n\
                     while USB launch accepts --stdio, --http and all explicit ADB trust pins. The\n\
                     --mock-* options, the --desktop-* options and a positional TCP address are rejected there.\n\
                     Every bind address must be numeric loopback."
                );
                return Ok(None);
            }
            "--stdio" => {
                config.stdio = true;
                config.tcp = None;
            }
            "--http" => {
                config.http = Some(args.next().ok_or("--http needs an address")?);
            }
            "--backend" => {
                let value = args
                    .next()
                    .ok_or("--backend needs a value (supported: mock, android, desktop, phone)")?;
                config.backend = BackendKind::parse(&value)?;
            }
            "--adb-path" => {
                let value = args.next().ok_or("--adb-path needs a value")?;
                if value.trim().is_empty() {
                    return Err("--adb-path must not be empty".into());
                }
                config.adb_path = Some(value);
            }
            "--adb-sha256" => {
                let value = args.next().ok_or("--adb-sha256 needs a value")?;
                if value.len() != 64 || !value.bytes().all(|byte| byte.is_ascii_hexdigit()) {
                    return Err("--adb-sha256 must be 64 hexadecimal characters".into());
                }
                config.adb_sha256 = Some(value.to_ascii_lowercase());
            }
            "--adb-version" => {
                let value = args.next().ok_or("--adb-version needs a value")?;
                if value.trim().is_empty() || value.len() > 64 {
                    return Err("--adb-version must be a bounded non-empty value".into());
                }
                config.adb_version = Some(value);
            }
            "--mock-failure" => {
                let value = args.next().ok_or("--mock-failure needs a value")?;
                config.failure = MockFailure::parse(&value).ok_or("invalid mock failure")?;
            }
            "--mock-delay-ms" => {
                let value = args.next().ok_or("--mock-delay-ms needs a value")?;
                let millis = value.parse::<u64>().map_err(|_| "invalid mock delay")?;
                config.delay = Duration::from_millis(millis);
            }
            "--read-timeout-ms" => {
                let value = args.next().ok_or("--read-timeout-ms needs a value")?;
                let millis = value.parse::<u64>().map_err(|_| "invalid read timeout")?;
                if millis == 0 || millis > 60_000 {
                    return Err("read timeout must be between 1 and 60000 ms".into());
                }
                config.read_timeout = Duration::from_millis(millis);
            }
            "--desktop-platform" => {
                let value = args.next().ok_or("--desktop-platform needs a value")?;
                config.desktop_platform = DesktopPlatformArg::parse(&value)?;
                config.desktop_flags_used = true;
            }
            "--desktop-mode" => {
                let value = args.next().ok_or("--desktop-mode needs a value")?;
                config.desktop_mode = DesktopModeArg::parse(&value)?;
                config.desktop_flags_used = true;
            }
            "--desktop-store" => {
                let value = args.next().ok_or("--desktop-store needs a value")?;
                config.desktop_store = DesktopStoreArg::parse(&value)?;
                config.desktop_flags_used = true;
            }
            "--desktop-api" => {
                let value = args.next().ok_or("--desktop-api needs an address")?;
                config.desktop_api = Some(value);
                config.desktop_flags_used = true;
            }
            "--phone-api" => {
                let value = args.next().ok_or("--phone-api needs an address")?;
                config.phone_api = Some(value);
            }
            "--launch" => {
                let value = args.next().ok_or("--launch needs a value")?;
                config.launch = Some(LaunchBackend::parse(&value)?);
            }
            "--usb-pin" => {
                if config.usb_pin.is_some() {
                    return Err("duplicate USB binding".into());
                }
                let serial = args.next().ok_or("missing USB serial")?;
                let transport = args
                    .next()
                    .and_then(|v| v.parse::<u64>().ok())
                    .filter(|v| *v > 0)
                    .ok_or("invalid transport id")?;
                config.usb_pin = Some((serial, transport));
            }
            "--launch-stop-ui" => {
                #[cfg(target_os = "macos")]
                {
                    launch_mac::guard::client()
                        .map_err(|error| format!("launch stop UI failed: {}", error.as_str()))?;
                    return Ok(None);
                }
                #[cfg(not(target_os = "macos"))]
                return Err("--launch-stop-ui is not supported on this platform".into());
            }
            _ if arg.starts_with('-') => return Err(format!("unknown option: {arg}")),
            _ => {
                if positional.replace(arg).is_some() {
                    return Err("only one positional bind address is allowed".into());
                }
            }
        }
    }
    finalize_config(config, positional).map(Some)
}

fn finalize_config(mut config: Config, positional: Option<String>) -> Result<Config, String> {
    if config.backend == BackendKind::Desktop {
        if positional.is_some() {
            return Err(
                "--backend desktop does not take a positional TCP address; use --desktop-api"
                    .into(),
            );
        }
        // The desktop direction starts no phone controller and no legacy TCP
        // listener. Keep the default address out of the phone path.
        config.tcp = None;
    } else if config.backend == BackendKind::Phone {
        if positional.is_some() {
            return Err(
                "--backend phone does not take a positional TCP address; use --phone-api".into(),
            );
        }
        // The phone direction serves only the closed phone API listener. It
        // starts no legacy controller, so it binds no legacy TCP listener.
        config.tcp = None;
    } else if !config.stdio
        && let Some(bind) = positional
    {
        config.tcp = Some(bind);
    }
    validate_config(&config)?;
    Ok(config)
}

fn validate_config(config: &Config) -> Result<(), String> {
    if config.stdio && config.http.is_some() && config.launch.is_none() {
        return Err("--stdio cannot be combined with --http".into());
    }
    if config.backend == BackendKind::Mock && config.adb_path.is_some() {
        return Err("--adb-path requires --backend android".into());
    }
    if config.backend != BackendKind::Mock
        && (config.failure != MockFailure::None || config.delay != Duration::ZERO)
    {
        return Err("--mock-failure and --mock-delay-ms require --backend mock".into());
    }
    if config.backend != BackendKind::Desktop && config.desktop_flags_used {
        return Err("--desktop-* options require --backend desktop".into());
    }
    if config.backend != BackendKind::Phone && config.phone_api.is_some() {
        return Err("--phone-api requires --backend phone".into());
    }
    if config.launch.is_some() != config.usb_pin.is_some()
        || (config.launch.is_some()
            && (config.backend != BackendKind::Phone
                || !config.stdio
                || config.phone_api.is_some()))
    {
        return Err("USB launch requires --backend phone --stdio, an explicit USB pin, and no network listener".into());
    }
    if config.launch.is_some()
        && (config.adb_path.is_none()
            || config.adb_sha256.is_none()
            || config.adb_version.is_none())
    {
        return Err(
            "USB launch requires explicit --adb-path, --adb-sha256, and --adb-version".into(),
        );
    }
    if config.launch.is_none() && (config.adb_sha256.is_some() || config.adb_version.is_some()) {
        return Err("--adb-sha256 and --adb-version require USB launch".into());
    }
    if config.backend == BackendKind::Desktop {
        if config.stdio {
            return Err("--backend desktop cannot be combined with --stdio".into());
        }
        if config.http.is_some() {
            return Err("--backend desktop cannot be combined with --http".into());
        }
        if config.adb_path.is_some() {
            return Err("--backend desktop does not use --adb-path".into());
        }
        let desktop_api = config
            .desktop_api
            .as_deref()
            .unwrap_or(DEFAULT_DESKTOP_API_ADDR);
        loopback_addr(desktop_api)?;
    }
    if config.backend == BackendKind::Phone {
        if config.stdio && config.launch.is_none() {
            return Err("--backend phone cannot be combined with --stdio".into());
        }
        if config.http.is_some() && config.launch.is_none() {
            return Err(
                "--backend phone cannot be combined with --http unless USB launch is enabled"
                    .into(),
            );
        }
        if config.adb_path.is_some() && config.launch.is_none() {
            return Err("--backend phone does not use --adb-path outside USB launch".into());
        }
        let phone_api = config
            .phone_api
            .as_deref()
            .unwrap_or(DEFAULT_PHONE_API_ADDR);
        loopback_addr(phone_api)?;
    }
    if let Some(bind) = &config.tcp {
        loopback_addr(bind)?;
    }
    if let Some(bind) = &config.http {
        loopback_addr(bind)?;
    }
    Ok(())
}

pub(crate) fn respond(line: &str, core: &Controller) -> Response {
    if line.len() > MAX_REQUEST_BYTES {
        return Response::error("request_too_large");
    }
    let request: Request = match serde_json::from_str(line) {
        Ok(request) => request,
        Err(_) => return Response::error("invalid_request"),
    };
    if let Request::Execute { action, .. } | Request::HumanInput { action, .. } = &request {
        eprintln!("mock action: {}", redact_action(action));
    }
    handle(request, core)
}

fn read_line_limited<R: BufRead>(reader: &mut R, max: usize) -> io::Result<Option<Vec<u8>>> {
    let mut line = Vec::with_capacity(max.min(8 * 1024));
    loop {
        let available = reader.fill_buf()?;
        if available.is_empty() {
            return if line.is_empty() {
                Ok(None)
            } else {
                Err(io::Error::new(
                    io::ErrorKind::UnexpectedEof,
                    "incomplete request",
                ))
            };
        }
        let newline = available.iter().position(|byte| *byte == b'\n');
        let needed = newline.map_or(available.len(), |index| index + 1);
        if line.len() + needed > max {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "request too large",
            ));
        }
        line.extend_from_slice(&available[..needed]);
        reader.consume(needed);
        if newline.is_some() {
            return Ok(Some(line));
        }
    }
}

fn line_error_response(error: io::Error) -> Response {
    match error.kind() {
        io::ErrorKind::UnexpectedEof => Response::error("invalid_request"),
        io::ErrorKind::TimedOut | io::ErrorKind::WouldBlock => Response::error("request_timeout"),
        io::ErrorKind::InvalidData => Response::error("request_too_large"),
        _ => Response::error("invalid_request"),
    }
}

fn write_response(writer: &mut impl Write, response: &Response) -> io::Result<()> {
    writeln!(writer, "{}", serde_json::to_string(response).unwrap())?;
    writer.flush()
}

fn serve_stdio(core: &Controller) {
    let stdin = io::stdin();
    let mut reader = BufReader::new(stdin.lock());
    let mut writer = io::BufWriter::new(io::stdout().lock());
    loop {
        match read_line_limited(&mut reader, MAX_REQUEST_BYTES) {
            Ok(None) => return,
            Err(error) => {
                let _ = write_response(&mut writer, &line_error_response(error));
                return;
            }
            Ok(Some(bytes)) => {
                let response = match String::from_utf8(bytes) {
                    Ok(line) => respond(&line, core),
                    Err(_) => Response::error("invalid_request"),
                };
                if write_response(&mut writer, &response).is_err() {
                    return;
                }
            }
        }
    }
}

fn serve_tcp(listener: TcpListener, core: Controller, read_timeout: Duration) {
    for stream in listener.incoming() {
        match stream {
            Ok(stream) => {
                let _ = stream.set_read_timeout(Some(read_timeout));
                let core = core.clone();
                thread::spawn(move || {
                    let mut writer = match stream.try_clone() {
                        Ok(writer) => writer,
                        Err(_) => return,
                    };
                    let mut reader = BufReader::new(stream);
                    loop {
                        match read_line_limited(&mut reader, MAX_REQUEST_BYTES) {
                            Ok(None) => return,
                            Err(error) => {
                                let _ = write_response(&mut writer, &line_error_response(error));
                                return;
                            }
                            Ok(Some(bytes)) => {
                                let response = match String::from_utf8(bytes) {
                                    Ok(line) => respond(&line, &core),
                                    Err(_) => Response::error("invalid_request"),
                                };
                                if write_response(&mut writer, &response).is_err() {
                                    return;
                                }
                            }
                        }
                    }
                });
            }
            Err(error) => {
                eprintln!("tcp accept error: {error}");
                break;
            }
        }
    }
    drop(listener);
}

/// Resolve the adb executable to use for `--backend android`.
///
/// Returns `(path, probed)`. An explicit `--adb-path` (or `MGO_ADB_PATH`, via
/// `resolve_adb_path`) is always probed so a missing override reports its own
/// path. When no adb can be found at all, no probe is attempted and the caller
/// reports "not found" with the searched locations.
fn resolve_android_adb(override_path: Option<&str>) -> (String, bool) {
    if let Some(path) = override_path {
        return (path.to_string(), true);
    }
    match resolve_adb_path() {
        Some(path) => (path.display().to_string(), true),
        None => ("adb".into(), false),
    }
}

/// One read-only startup probe for `--backend android`.
///
/// This is enumeration only (`adb devices -l`): it never connects, approves
/// pairing, runs a shell command, or injects input. It exists so the human can
/// see which state the attached device is in, including the unauthorized
/// "pairing required" state that must fail closed.
fn android_startup_report(backend: &AdbAndroidBackend, adb_path: &str, discovered: bool) -> String {
    if !discovered {
        return "adb=not-found (checked MGO_ADB_PATH, PATH, ANDROID_HOME, ANDROID_SDK_ROOT, \
                and the standard macOS/Linux SDK locations); status=adb-unavailable; \
                real-device backend selected, not falling back to mock"
            .into();
    }
    match backend.discover_devices() {
        Err(AndroidError::AdbUnavailable) => format!(
            "adb={adb_path} status=adb-unavailable (not found or not executable); \
             real-device backend selected, not falling back to mock"
        ),
        Err(error) => format!(
            "adb={adb_path} status=probe-failed ({error}); \
             real-device backend selected, not falling back to mock"
        ),
        Ok(devices) if devices.is_empty() => format!(
            "adb={adb_path} status=adb-available devices=0 (no device attached); \
             real-device backend selected, not falling back to mock"
        ),
        Ok(devices) => {
            let online = devices.iter().filter(|device| device.online).count();
            let pairing = devices
                .iter()
                .filter(|device| device.trust == TrustState::PairingRequired)
                .count();
            let hint = if pairing > 0 {
                "; approve the USB debugging prompt on the phone"
            } else {
                ""
            };
            format!(
                "adb={adb_path} status=adb-available devices={} online={online} \
                 not-ready={} pairing-required={pairing}{hint}; \
                 real-device backend unverified, not falling back to mock",
                devices.len(),
                devices.len() - online
            )
        }
    }
}

/// Start the desktop direction. This path never constructs the phone
/// `Controller`, never binds the phone TCP/HTTP listeners, and never selects a
/// phone or mock-phone target.
fn run_desktop(config: &Config) {
    let store_label = config.desktop_store.label();
    let store = match config.desktop_store.build() {
        Ok(store) => store,
        Err(error) => {
            eprintln!("{error}");
            std::process::exit(2);
        }
    };
    let audit = Arc::new(MemoryDesktopAuditSink::new());
    let clock = Arc::new(SystemDesktopClock::new());
    let host = match DesktopHost::new(
        store,
        audit.clone(),
        clock.clone(),
        config.desktop_platform.platform(),
        config.desktop_mode.mode(),
    ) {
        Ok(host) => host,
        Err(error) => {
            eprintln!("desktop host init failed: {error:?}");
            std::process::exit(2);
        }
    };
    let dispatcher = DesktopApiDispatcher::new(host.runtime_arc(), clock, audit);
    let server = Arc::new(DesktopApiServer::new(
        dispatcher,
        host.description(store_label, false),
    ));
    let addr = config
        .desktop_api
        .as_deref()
        .unwrap_or(DEFAULT_DESKTOP_API_ADDR);
    let listener = match TcpListener::bind(addr) {
        Ok(listener) => listener,
        Err(error) => {
            eprintln!("desktop api bind {addr} failed: {error}");
            std::process::exit(2);
        }
    };
    eprintln!(
        "mgo-daemon backend=desktop platform={} mode={} store={}(durable=false) desktop_api={addr} authority=desktop-runtime-v1",
        config.desktop_platform.label(),
        config.desktop_mode.mode().as_str(),
        store_label,
    );
    if let Err(error) = mgo_desktop_host::desktop_api::serve(listener, server) {
        eprintln!("desktop api error: {error}");
        std::process::exit(1);
    }
}

/// Start the phone API direction. It binds one deterministic hosted-lane
/// `SessionRuntime` to the loopback-only phone API listener. No real device,
/// ADB, credential, account, or network service is contacted, and there is no
/// fallback to another authority.
fn run_phone(config: &Config) {
    if let Some((serial, transport)) = &config.usb_pin {
        #[cfg(target_os = "macos")]
        if let Err(error) = launch_mac::serve(
            serial,
            *transport,
            config.adb_path.as_deref(),
            config.adb_sha256.as_deref(),
            config.adb_version.as_deref(),
            config.http.as_deref(),
        ) {
            eprintln!("{}", error.as_str());
            std::process::exit(2);
        } else {
            return;
        }
        #[cfg(not(target_os = "macos"))]
        {
            let _ = (serial, transport);
            eprintln!("unsupported_capability");
            std::process::exit(2);
        }
    }
    let server = match PhoneApiServer::new() {
        Ok(server) => Arc::new(server),
        Err(error) => {
            eprintln!("{error}");
            std::process::exit(2);
        }
    };
    let addr = config
        .phone_api
        .as_deref()
        .unwrap_or(DEFAULT_PHONE_API_ADDR);
    let listener = match TcpListener::bind(addr) {
        Ok(listener) => listener,
        Err(error) => {
            eprintln!("phone api bind {addr} failed: {error}");
            std::process::exit(2);
        }
    };
    eprintln!(
        "mgo-daemon backend=phone phone_api={addr} authority=session-runtime-v1 \
         device={PHONE_DEVICE_ID} store=memory(durable=false) device_operations=none"
    );
    if let Err(error) = mgo_daemon::phone_api_server::serve(listener, server) {
        eprintln!("phone api error: {error}");
        std::process::exit(1);
    }
}

#[cfg(target_os = "macos")]
mod launch_mac;

fn main() {
    let config = match parse_args() {
        Ok(Some(config)) => config,
        Ok(None) => return,
        Err(error) => {
            eprintln!("{error}");
            std::process::exit(2);
        }
    };
    if config.backend == BackendKind::Desktop {
        run_desktop(&config);
        return;
    }
    if config.backend == BackendKind::Phone {
        run_phone(&config);
        return;
    }
    // Construct and probe the backend before binding listeners so a slow or
    // missing adb cannot delay the first accepted request past a client read
    // deadline.
    let backend: Arc<dyn Backend>;
    let backend_label: String;
    match config.backend {
        BackendKind::Mock => {
            backend = Arc::new(MockAndroidBackend::new(config.failure, config.delay));
            backend_label = "mock-only".into();
        }
        BackendKind::Android => {
            let (adb_path, discovered) = resolve_android_adb(config.adb_path.as_deref());
            let concrete = Arc::new(AdbAndroidBackend::new(adb_path.clone(), None));
            let report = android_startup_report(&concrete, &adb_path, discovered);
            backend = concrete;
            backend_label = format!("backend={} {report}", config.backend.label());
        }
        BackendKind::Desktop => unreachable!("desktop handled above"),
        BackendKind::Phone => unreachable!("phone handled above"),
    }
    let tcp_listener = config
        .tcp
        .as_deref()
        .map(|bind| TcpListener::bind(bind).expect("bind tcp"));
    let http_listener = config
        .http
        .as_deref()
        .map(|bind| TcpListener::bind(bind).expect("bind http"));
    let core = Controller::new(Some(backend));
    if let Some(listener) = http_listener {
        let core = core.clone();
        thread::spawn(move || mgo_daemon::http::serve(listener, core));
    }
    eprintln!(
        "mgo-daemon session={} {}{}",
        core.session_id(),
        backend_label,
        config
            .tcp
            .as_deref()
            .map_or_else(String::new, |bind| format!(" tcp={bind}"))
    );
    if config.stdio {
        serve_stdio(&core);
    } else if let Some(listener) = tcp_listener {
        serve_tcp(listener, core, config.read_timeout);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use mgo_backend_android::MockAndroidBackend;
    use std::io::Cursor;

    fn core() -> Controller {
        Controller::new(Some(Arc::new(MockAndroidBackend::new(
            MockFailure::None,
            Duration::ZERO,
        ))))
    }

    #[test]
    fn malformed_and_large_requests_are_rejected() {
        let core = core();
        assert_eq!(respond("{", &core), Response::error("invalid_request"));
        assert_eq!(
            respond(&"x".repeat(MAX_REQUEST_BYTES + 1), &core),
            Response::error("request_too_large")
        );
    }

    #[test]
    fn line_reader_handles_eof_and_enforces_limit() {
        let mut reader = Cursor::new(b"{}\n");
        assert_eq!(
            read_line_limited(&mut reader, 3).unwrap(),
            Some(b"{}\n".to_vec())
        );
        assert_eq!(read_line_limited(&mut reader, 3).unwrap(), None);
        assert_eq!(
            read_line_limited(&mut Cursor::new(b"12\n"), 3).unwrap(),
            Some(b"12\n".to_vec())
        );
        assert_eq!(
            read_line_limited(&mut Cursor::new(b"1234\n"), 3)
                .unwrap_err()
                .kind(),
            io::ErrorKind::InvalidData
        );
        assert_eq!(
            read_line_limited(&mut Cursor::new(b"{}"), 3)
                .unwrap_err()
                .kind(),
            io::ErrorKind::UnexpectedEof
        );
        assert_eq!(
            line_error_response(io::Error::new(io::ErrorKind::TimedOut, "timeout")),
            Response::error("request_timeout")
        );
    }

    #[test]
    fn non_loopback_bind_is_rejected() {
        assert!(loopback_addr("127.0.0.1:8787").is_ok());
        assert!(loopback_addr("[::1]:8787").is_ok());
        assert!(loopback_addr("0.0.0.0:8787").is_err());
        assert!(loopback_addr("192.168.1.2:8787").is_err());
    }

    #[test]
    fn action_logging_is_redacted() {
        let core = core();
        let response = respond(
            r#"{"op":"human_input","device_id":"local","action":{"action":"input_text","params":{"text":"secret123"}}}"#,
            &core,
        );
        assert!(response.ok);
        assert!(
            !serde_json::to_string(&response)
                .unwrap()
                .contains("secret123")
        );
    }

    #[test]
    fn default_backend_is_the_mock() {
        let config = Config::default();
        assert_eq!(config.backend, BackendKind::Mock);
        assert!(config.adb_path.is_none());
        assert_eq!(config.failure, MockFailure::None);
        assert_eq!(config.delay, Duration::ZERO);
    }

    #[test]
    fn backend_selection_refuses_unknown_names_and_names_the_choices() {
        assert_eq!(BackendKind::parse("mock"), Ok(BackendKind::Mock));
        assert_eq!(BackendKind::parse("android"), Ok(BackendKind::Android));
        assert_eq!(BackendKind::parse("desktop"), Ok(BackendKind::Desktop));
        assert_eq!(BackendKind::parse("phone"), Ok(BackendKind::Phone));
        let error = BackendKind::parse("adb").unwrap_err();
        assert!(error.contains("unsupported backend"), "{error}");
        assert!(error.contains("mock"), "{error}");
        assert!(error.contains("android"), "{error}");
        assert!(error.contains("desktop"), "{error}");
        assert!(error.contains("phone"), "{error}");
        assert_eq!(BackendKind::Desktop.label(), "desktop");
        assert_eq!(BackendKind::Phone.label(), "phone");
    }

    #[test]
    fn phone_usb_launch_accepts_explicit_adb_trust_configuration() {
        let config = Config {
            backend: BackendKind::Phone,
            stdio: true,
            http: Some("127.0.0.1:8788".into()),
            launch: Some(LaunchBackend::LocalUsb),
            usb_pin: Some(("SERIAL".into(), 15)),
            adb_path: Some("/absolute/path/to/adb".into()),
            adb_sha256: Some("a".repeat(64)),
            adb_version: Some("37.0.1-15733141".into()),
            ..Config::default()
        };
        assert!(finalize_config(config, None).is_ok());
    }

    #[test]
    fn phone_backend_rejects_every_legacy_option() {
        let phone = Config {
            backend: BackendKind::Phone,
            ..Config::default()
        };
        assert!(finalize_config(phone, None).is_ok());

        for rejected in [
            Config {
                backend: BackendKind::Phone,
                stdio: true,
                tcp: None,
                ..Config::default()
            },
            Config {
                backend: BackendKind::Phone,
                http: Some("127.0.0.1:8788".into()),
                ..Config::default()
            },
            Config {
                backend: BackendKind::Phone,
                adb_path: Some("adb".into()),
                ..Config::default()
            },
            Config {
                backend: BackendKind::Phone,
                delay: Duration::from_millis(5),
                ..Config::default()
            },
            Config {
                backend: BackendKind::Phone,
                desktop_flags_used: true,
                ..Config::default()
            },
        ] {
            assert!(finalize_config(rejected, None).is_err());
        }

        let positional = Config {
            backend: BackendKind::Phone,
            ..Config::default()
        };
        let error = finalize_config(positional, Some("127.0.0.1:8787".into())).unwrap_err();
        assert!(error.contains("positional"), "{error}");
        assert!(error.contains("--phone-api"), "{error}");

        let phone_flags_on_mock = Config {
            phone_api: Some("127.0.0.1:8791".into()),
            ..Config::default()
        };
        let error = finalize_config(phone_flags_on_mock, None).unwrap_err();
        assert!(error.contains("--backend phone"), "{error}");
    }

    #[test]
    fn phone_api_address_must_be_numeric_loopback() {
        for accepted in ["127.0.0.1:8791", "[::1]:8791"] {
            let config = Config {
                backend: BackendKind::Phone,
                phone_api: Some(accepted.into()),
                ..Config::default()
            };
            assert!(finalize_config(config, None).is_ok(), "{accepted}");
        }
        for rejected in ["0.0.0.0:8791", "192.168.1.2:8791", "localhost:8791"] {
            let config = Config {
                backend: BackendKind::Phone,
                phone_api: Some(rejected.into()),
                ..Config::default()
            };
            assert!(finalize_config(config, None).is_err(), "{rejected}");
        }
        // The documented default is itself numeric loopback.
        assert!(loopback_addr(DEFAULT_PHONE_API_ADDR).is_ok());
    }

    #[test]
    fn phone_backend_never_keeps_the_legacy_tcp_listener() {
        let config = finalize_config(
            Config {
                backend: BackendKind::Phone,
                ..Config::default()
            },
            None,
        )
        .unwrap();
        assert!(
            config.tcp.is_none(),
            "phone must not bind the legacy controller listener"
        );
        assert!(config.http.is_none());
        assert!(!config.stdio);
        assert!(config.phone_api.is_none());
    }

    #[test]
    fn desktop_arguments_have_documented_defaults_and_parse_their_choices() {
        let config = Config::default();
        assert_eq!(config.desktop_platform, DesktopPlatformArg::host_default());
        assert_eq!(config.desktop_mode, DesktopModeArg::Mock);
        assert_eq!(config.desktop_store, DesktopStoreArg::Memory);
        assert!(config.desktop_api.is_none());
        assert!(!config.desktop_flags_used);
        assert_eq!(
            DesktopPlatformArg::parse("macos"),
            Ok(DesktopPlatformArg::MacOs)
        );
        assert_eq!(
            DesktopPlatformArg::parse("windows"),
            Ok(DesktopPlatformArg::Windows)
        );
        assert_eq!(
            DesktopPlatformArg::parse("linux"),
            Ok(DesktopPlatformArg::Linux)
        );
        assert_eq!(DesktopModeArg::parse("native"), Ok(DesktopModeArg::Native));
        assert_eq!(
            DesktopStoreArg::parse("unavailable"),
            Ok(DesktopStoreArg::Unavailable)
        );
        assert!(DesktopPlatformArg::parse("ios").is_err());
        assert!(DesktopModeArg::parse("auto").is_err());
        assert!(DesktopStoreArg::parse("sqlite").is_err());
    }

    #[test]
    fn desktop_backend_rejects_every_phone_and_mock_option() {
        let desktop = Config {
            backend: BackendKind::Desktop,
            ..Config::default()
        };
        assert!(finalize_config(desktop, None).is_ok());

        let with_stdio = Config {
            backend: BackendKind::Desktop,
            stdio: true,
            tcp: None,
            ..Config::default()
        };
        assert!(finalize_config(with_stdio, None).is_err());

        let with_http = Config {
            backend: BackendKind::Desktop,
            http: Some("127.0.0.1:8788".into()),
            ..Config::default()
        };
        assert!(finalize_config(with_http, None).is_err());

        let with_positional = Config {
            backend: BackendKind::Desktop,
            ..Config::default()
        };
        let error = finalize_config(with_positional, Some("127.0.0.1:8787".into())).unwrap_err();
        assert!(error.contains("positional"), "{error}");

        let with_adb = Config {
            backend: BackendKind::Desktop,
            adb_path: Some("adb".into()),
            ..Config::default()
        };
        assert!(finalize_config(with_adb, None).is_err());

        let with_mock_flags = Config {
            backend: BackendKind::Desktop,
            delay: Duration::from_millis(5),
            ..Config::default()
        };
        assert!(finalize_config(with_mock_flags, None).is_err());

        let desktop_flags_on_mock = Config {
            desktop_flags_used: true,
            ..Config::default()
        };
        let error = finalize_config(desktop_flags_on_mock, None).unwrap_err();
        assert!(error.contains("--backend desktop"), "{error}");
    }

    #[test]
    fn desktop_backend_never_keeps_the_phone_tcp_listener() {
        let config = finalize_config(
            Config {
                backend: BackendKind::Desktop,
                ..Config::default()
            },
            None,
        )
        .unwrap();
        assert!(
            config.tcp.is_none(),
            "desktop must not bind the phone listener"
        );
        assert!(config.http.is_none());
        assert!(!config.stdio);
    }

    #[test]
    fn desktop_api_address_must_be_numeric_loopback() {
        for accepted in ["127.0.0.1:8790", "[::1]:8790"] {
            let config = Config {
                backend: BackendKind::Desktop,
                desktop_api: Some(accepted.into()),
                desktop_flags_used: true,
                ..Config::default()
            };
            assert!(finalize_config(config, None).is_ok(), "{accepted}");
        }
        for rejected in ["0.0.0.0:8790", "192.168.1.2:8790", "localhost:8790"] {
            let config = Config {
                backend: BackendKind::Desktop,
                desktop_api: Some(rejected.into()),
                desktop_flags_used: true,
                ..Config::default()
            };
            assert!(finalize_config(config, None).is_err(), "{rejected}");
        }
    }

    #[test]
    fn desktop_store_variants_build_without_a_phone_backend() {
        assert_eq!(DesktopStoreArg::Memory.label(), "memory");
        assert_eq!(DesktopStoreArg::Unavailable.label(), "unavailable");
        assert!(DesktopStoreArg::Memory.build().is_ok());
        assert!(DesktopStoreArg::Unavailable.build().is_ok());
    }
}
