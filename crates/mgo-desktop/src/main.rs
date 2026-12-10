use clap::Parser;
use mgo_daemon::{DaemonConfig, start_daemon};
use mgo_desktop::app::{APP_DISPLAY_NAME, DesktopAppConfig, run_native_window};
use mgo_desktop::smoke::run_smoke_mock;
use mgo_desktop::telemetry::{DecodeTelemetrySnapshot, format_verbose_telemetry_line};
use std::net::SocketAddr;
use tracing_subscriber::EnvFilter;

#[derive(Parser, Debug)]
#[command(
    name = "mgo-desktop",
    version,
    about = "mgo — Pure-Native Rust + GPU Minimalist Multi-Device Mirror"
)]
struct Args {
    /// Base URL of a running mgo-daemon (ignored when --spawn-daemon or --mock is used)
    #[arg(long, default_value = "http://127.0.0.1:17320")]
    daemon_url: String,

    /// Automatically start an in-process loopback mgo-daemon for 1-command standalone UX
    #[arg(long)]
    spawn_daemon: bool,

    /// Start an in-process synthetic `--mock` mgo-daemon (implies --spawn-daemon)
    #[arg(long)]
    mock: bool,

    /// Number of synthetic devices when running with --mock or --smoke-mock
    #[arg(long, default_value_t = 2)]
    mock_devices: usize,

    /// Run headless end-to-end WS + decode + 0ms preemption smoke verification and emit JSON
    #[arg(long, alias = "headless-smoke")]
    smoke_mock: bool,

    /// Window title for the native desktop mirror
    #[arg(long, default_value = APP_DISPLAY_NAME)]
    title: String,

    /// Opt-in debugging flag to include the host's own LocalDesktop in the mirror window (disabled by default to prevent Hall-of-Mirrors)
    #[arg(long, default_value_t = false)]
    include_local_desktop: bool,

    /// Emit periodic per-device decode & FPS telemetry logs to stdout (zero UI chrome)
    #[arg(long, short = 'v', default_value_t = false)]
    verbose: bool,
}

fn main() {
    tracing_subscriber::fmt()
        .with_writer(std::io::stderr)
        .with_env_filter(EnvFilter::from_default_env())
        .init();

    let args = Args::parse();
    let rt = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
        .expect("tokio runtime");

    if args.smoke_mock {
        let result = rt.block_on(run_smoke_mock(args.mock_devices));
        match result {
            Ok(metrics) => {
                if args.verbose {
                    for dev in &metrics.device_telemetry {
                        let snap = DecodeTelemetrySnapshot {
                            frames_decoded: dev.frames_decoded,
                            frames_dropped: dev.frames_dropped,
                            decode_p50_us: dev.decode_p50_us,
                            decode_p95_us: dev.decode_p95_us,
                            decode_max_us: dev.decode_max_us,
                            avg_fps: dev.avg_fps,
                            decoder_backend: dev.decoder_backend,
                        };
                        eprintln!("{}", format_verbose_telemetry_line(&dev.device_id, &snap));
                    }
                }
                println!("{}", serde_json::to_string_pretty(&metrics).unwrap());
                if !metrics.passed {
                    std::process::exit(1);
                }
            }
            Err(err) => {
                eprintln!("smoke-mock failed: {err}");
                std::process::exit(1);
            }
        }
        return;
    }

    let mut embedded_daemon = None;
    let daemon_url = if args.spawn_daemon || args.mock {
        let daemon = rt
            .block_on(start_daemon(DaemonConfig {
                bind_addr: SocketAddr::from(([127, 0, 0, 1], 0)),
                mock: args.mock,
                mock_devices: args.mock_devices,
                node_id: None,
                node_name: "mgo-desktop-local".to_string(),
                audit_path: None,
                ..Default::default()
            }))
            .unwrap_or_else(|e| {
                eprintln!("failed to start embedded mgo-daemon: {e}");
                std::process::exit(1);
            });
        let url = daemon.base_url();
        embedded_daemon = Some(daemon);
        url
    } else {
        args.daemon_url
    };

    let run_res = run_native_window(
        rt.handle().clone(),
        DesktopAppConfig {
            daemon_url,
            window_title: args.title,
            poll_interval_ms: 2_000,
            include_local_desktop: args.include_local_desktop,
            verbose_telemetry: args.verbose,
        },
    );

    if let Some(daemon) = embedded_daemon {
        rt.block_on(daemon.shutdown());
    }

    if let Err(err) = run_res {
        eprintln!("mgo-desktop error: {err}");
        std::process::exit(1);
    }
}

#[cfg(test)]
mod tests {
    use super::Args;
    use clap::Parser;

    #[test]
    fn default_cli_window_title_is_strictly_mgo() {
        let args = Args::parse_from(["mgo-desktop"]);
        assert_eq!(args.title, "mgo");
        assert!(!args.verbose);
    }

    #[test]
    fn cli_parses_verbose_flag() {
        let long = Args::parse_from(["mgo-desktop", "--verbose"]);
        assert!(long.verbose);
        let short = Args::parse_from(["mgo-desktop", "-v"]);
        assert!(short.verbose);
    }
}
