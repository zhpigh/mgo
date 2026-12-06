use mgo_backend_android::{
    AdbAndroidBackend, AndroidAdapter, AndroidError, MockAndroidBackend, MockFailure, TrustState,
    resolve_adb_path,
};
use mgo_core::{Backend, Controller};
use mgo_protocol::{Request, Response, handle, redact_action};
use std::{
    io::{self, BufRead, BufReader, Write},
    net::{SocketAddr, TcpListener},
    sync::Arc,
    thread,
    time::Duration,
};

const MAX_REQUEST_BYTES: usize = 65_536;

/// The backend a daemon invocation routes every action to.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum BackendKind {
    /// Deterministic mock contract backend. The default, unchanged behaviour.
    Mock,
    /// Compiled ADB adapter over `AdbTransport`, unverified against real hardware.
    Android,
}

impl BackendKind {
    fn parse(value: &str) -> Result<Self, String> {
        match value {
            "mock" => Ok(Self::Mock),
            "android" => Ok(Self::Android),
            _ => Err(format!(
                "unsupported backend {value:?}; supported backends are: mock, android"
            )),
        }
    }

    fn label(self) -> &'static str {
        match self {
            Self::Mock => "mock",
            Self::Android => "android-adb",
        }
    }
}

struct Config {
    tcp: Option<String>,
    http: Option<String>,
    stdio: bool,
    backend: BackendKind,
    adb_path: Option<String>,
    failure: MockFailure,
    delay: Duration,
    read_timeout: Duration,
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
                    "mgo-daemon [127.0.0.1:8787] [--stdio] [--http 127.0.0.1:8788] [--backend mock|android] [--adb-path PATH] [--mock-failure none|timeout|disconnect|error] [--mock-delay-ms N] [--read-timeout-ms N]\n\n\
                     Backend selection:\n\
                     \x20 --backend mock (default): deterministic mock contract. No ADB, scrcpy,\n\
                     \x20   real-device input, frame stream, or host pointer/keyboard path.\n\
                     \x20 --backend android: the compiled ADB backend over the real AdbTransport.\n\
                     \x20   Implemented against public ADB behavior but unverified against any real\n\
                     \x20   device. It fails closed when adb is unavailable or no authorized device\n\
                     \x20   is attached, and it never falls back to the mock backend.\n\n\
                     The mock options (--mock-failure, --mock-delay-ms) apply only to\n\
                     --backend mock. --adb-path overrides adb discovery for --backend android."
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
                    .ok_or("--backend needs a value (supported: mock, android)")?;
                config.backend = BackendKind::parse(&value)?;
            }
            "--adb-path" => {
                let value = args.next().ok_or("--adb-path needs a value")?;
                if value.trim().is_empty() {
                    return Err("--adb-path must not be empty".into());
                }
                config.adb_path = Some(value);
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
            _ if arg.starts_with('-') => return Err(format!("unknown option: {arg}")),
            _ => {
                if positional.replace(arg).is_some() {
                    return Err("only one positional bind address is allowed".into());
                }
            }
        }
    }
    if !config.stdio
        && let Some(bind) = positional
    {
        config.tcp = Some(bind);
    }
    if config.stdio && config.http.is_some() {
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
    if let Some(bind) = &config.tcp {
        loopback_addr(bind)?;
    }
    if let Some(bind) = &config.http {
        loopback_addr(bind)?;
    }
    Ok(Some(config))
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

fn main() {
    let config = match parse_args() {
        Ok(Some(config)) => config,
        Ok(None) => return,
        Err(error) => {
            eprintln!("{error}");
            std::process::exit(2);
        }
    };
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
        let error = BackendKind::parse("adb").unwrap_err();
        assert!(error.contains("unsupported backend"), "{error}");
        assert!(error.contains("mock"), "{error}");
        assert!(error.contains("android"), "{error}");
    }
}
