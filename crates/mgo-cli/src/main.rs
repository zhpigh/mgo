mod doctor;
mod macos_scratch;
mod mcp;
mod verify;

use clap::{Parser, Subcommand};
use mgo_core::{
    Action, ApprovalToken, ControlOwner, DaemonMetrics, FleetReadinessReport,
    OverallReadinessStatus, Platform, SessionView, StepStatus,
};
use mgo_daemon::{DaemonConfig, start_daemon, wait_for_shutdown_signal};
use serde_json::{Value, json};
use std::net::SocketAddr;
use std::path::PathBuf;
use tracing_subscriber::EnvFilter;
use uuid::Uuid;

#[derive(Parser)]
#[command(
    name = "mgo",
    version,
    about = "mgo — Unified Human-First Multi-Device Control"
)]
struct Cli {
    #[arg(long, default_value = "http://127.0.0.1:17320", global = true)]
    daemon_url: String,

    /// Emit machine-readable JSON on stdout (supported across all subcommands)
    #[arg(long, global = true)]
    json: bool,

    #[command(subcommand)]
    command: Commands,
}

#[derive(Subcommand)]
enum Commands {
    /// Run loopback-only mgo-daemon serving REST v2, WebSocket mirror, and Mirror UI
    Daemon {
        #[arg(long, default_value = "127.0.0.1:17320")]
        bind: SocketAddr,
        /// Optional peer mesh listener address (e.g. `0.0.0.0:17321`); enables LAN UDP discovery by default
        #[arg(long)]
        peer_bind: Option<SocketAddr>,
        /// Disable LAN UDP multicast auto-discovery even when `--peer-bind` is set
        #[arg(long)]
        no_lan_discovery: bool,
        #[arg(long)]
        mock: bool,
        #[arg(long, default_value_t = 2)]
        mock_devices: usize,
        #[arg(long, default_value = "mgo-local")]
        node_name: String,
        #[arg(long)]
        audit_path: Option<PathBuf>,
    },
    /// Probe local environment capabilities (host, android, ios, harmonyos, runtime)
    Doctor {
        /// Exit non-zero if any diagnostic check reports status "missing"
        #[arg(long)]
        strict: bool,
    },
    /// Evaluate dynamic per-device dual-end readiness (exit 0=all ready, 1=error, 2=needs human action)
    Readiness {
        /// Force fresh device discovery instead of reusing daemon's cached snapshot
        #[arg(long)]
        refresh: bool,
        /// Filter readiness output to a single device ID (e.g. `android:SERIAL`, `ios:UDID`, `desktop:macos-local`)
        #[arg(long)]
        device: Option<String>,
    },
    /// Run self-contained end-to-end invariant verification over loopback HTTP + WebSocket
    Verify {
        #[arg(long)]
        mock: bool,
        #[arg(long)]
        serial: Option<String>,
        /// Target real device ID (e.g. `macos-local` or `desktop:macos-local`)
        #[arg(long)]
        device: Option<String>,
        /// Run zero-side-effect real-host macOS verification on an isolated Cocoa scratch window
        #[arg(long)]
        real_macos_scratch: bool,
    },
    /// List discovered local, attached, mobile-self, and paired remote devices
    Devices,
    /// Manage fenced control/observation sessions
    Sessions {
        #[command(subcommand)]
        cmd: SessionCmd,
    },
    /// Capture read-only observe snapshot (PNG + UI tree) for a session
    Observe {
        #[arg(long)]
        session: Uuid,
    },
    /// Execute a fenced, idempotent AI action
    Action {
        #[arg(long)]
        session: Uuid,
        #[arg(long)]
        operation_id: Option<Uuid>,
        #[arg(long)]
        app_id: Option<String>,
        /// Daemon-signed human ApprovalToken JSON (issued via `mgo approve` or POST /human/approve)
        #[arg(long)]
        approval_token: Option<String>,
        #[command(subcommand)]
        kind: ActionCmd,
    },
    /// Issue a daemon-signed, single-use human approval token bound to a high-risk action
    Approve {
        #[arg(long)]
        session: Uuid,
        #[arg(long)]
        app_id: Option<String>,
        #[arg(long, default_value = "cli-owner")]
        approver: String,
        #[arg(long)]
        ttl_ms: Option<u64>,
        #[command(subcommand)]
        kind: ActionCmd,
    },
    /// 0ms immediate human takeover preempting any AI lease
    Takeover {
        #[arg(long)]
        session: Uuid,
        #[arg(long, default_value = "cli_takeover")]
        reason: String,
    },
    /// Release human control back to Idle
    Release {
        #[arg(long)]
        session: Uuid,
    },
    /// Query redacted audit trail and coverage status
    Audit {
        #[arg(long)]
        session: Option<Uuid>,
        #[arg(long)]
        limit: Option<usize>,
    },
    /// Show real-time daemon metrics, audit stats, and per-session WS telemetry
    Stats,
    /// Discover, pair, authorize, and manage remote MgoNode peers (pairing != authorization)
    #[command(visible_alias = "pair")]
    Peer {
        #[command(subcommand)]
        cmd: PeerCmd,
    },
    /// Start stdio JSON-RPC 2.0 MCP server backed by mgo-daemon
    Mcp,
    /// Launch the pure-native Rust + GPU minimalist multi-device desktop mirror (`mgo-desktop`)
    #[command(visible_alias = "desktop")]
    Ui {
        /// Automatically start an in-process loopback mgo-daemon
        #[arg(long)]
        spawn_daemon: bool,
        /// Start with synthetic `--mock` devices (implies --spawn-daemon)
        #[arg(long)]
        mock: bool,
        /// Number of synthetic mock devices
        #[arg(long, default_value_t = 2)]
        mock_devices: usize,
        /// Run headless end-to-end WS + decode + 0ms preemption smoke test
        #[arg(long, alias = "headless-smoke")]
        smoke_mock: bool,
    },
}

#[derive(Subcommand)]
enum SessionCmd {
    List,
    Open {
        #[arg(long)]
        device: String,
    },
    Status {
        #[arg(long)]
        session: Uuid,
    },
    Close {
        #[arg(long)]
        session: Uuid,
    },
}

#[derive(Subcommand)]
enum ActionCmd {
    Tap {
        x: i32,
        y: i32,
    },
    Swipe {
        x1: i32,
        y1: i32,
        x2: i32,
        y2: i32,
        #[arg(default_value_t = 250)]
        duration_ms: u32,
    },
    Key {
        key: String,
    },
    Text {
        text: String,
    },
    LaunchApp {
        app_id: String,
    },
    Home,
    Back,
}

#[derive(Subcommand)]
enum PeerCmd {
    /// List auto-discovered MgoNode peers on the local LAN (`GET /api/v2/peer/discovered`)
    Discover,
    Init {
        #[arg(long)]
        peer_name: String,
        #[arg(long)]
        base_url: String,
        #[arg(long)]
        peer_id: Option<String>,
    },
    Confirm {
        #[arg(long)]
        pairing_id: Uuid,
        #[arg(long)]
        code: String,
    },
    Authorize {
        #[arg(long)]
        peer_id: String,
    },
    List,
    Revoke {
        #[arg(long)]
        peer_id: String,
    },
}

#[tokio::main]
async fn main() {
    tracing_subscriber::fmt()
        .with_writer(std::io::stderr)
        .with_env_filter(EnvFilter::from_default_env())
        .init();

    let cli = Cli::parse();
    let as_json = cli.json;
    let is_doctor = matches!(cli.command, Commands::Doctor { .. });
    let exit_code = match run(cli).await {
        Ok(code) => code,
        Err(err) => {
            if !as_json {
                eprintln!("error: {err}");
            }
            std::process::exit(1);
        }
    };
    if is_doctor || exit_code != 0 {
        // Flush and exit immediately so a timed-out OS tool probe whose detached
        // grandchild holds an inherited stdio pipe cannot stall Tokio Runtime::drop(),
        // and non-zero structured exit codes (e.g. `2` = needs human action) propagate cleanly.
        let _ = std::io::Write::flush(&mut std::io::stdout());
        let _ = std::io::Write::flush(&mut std::io::stderr());
        std::process::exit(exit_code);
    }
}

async fn send_and_emit(req: reqwest::RequestBuilder, as_json: bool) -> Result<Value, String> {
    let resp = req.send().await.map_err(|e| {
        if as_json {
            println!("{}", json!({ "error": e.to_string() }));
        }
        e.to_string()
    })?;
    let status = resp.status();
    let val: Value = resp.json().await.map_err(|e| {
        if as_json {
            println!("{}", json!({ "error": e.to_string() }));
        }
        e.to_string()
    })?;
    println!("{}", serde_json::to_string_pretty(&val).unwrap());
    if !status.is_success() {
        return Err(format!("daemon returned HTTP {status}"));
    }
    Ok(val)
}

async fn run(cli: Cli) -> Result<i32, String> {
    let base = cli.daemon_url.trim_end_matches('/').to_string();
    let as_json = cli.json;
    let http = reqwest::Client::builder()
        .no_proxy()
        .timeout(std::time::Duration::from_secs(15))
        .build()
        .map_err(|e| e.to_string())?;

    match cli.command {
        Commands::Daemon {
            bind,
            peer_bind,
            no_lan_discovery,
            mock,
            mock_devices,
            node_name,
            audit_path,
        } => {
            let running = start_daemon(DaemonConfig {
                bind_addr: bind,
                mock,
                mock_devices,
                node_id: None,
                node_name,
                audit_path,
                peer_bind_addr: peer_bind,
                lan_discovery: None,
                disable_lan_discovery: no_lan_discovery,
            })
            .await?;
            println!(
                "mgo daemon listening on {} (mock={mock}, peer={})",
                running.base_url(),
                running.peer_base_url().as_deref().unwrap_or("disabled")
            );
            let signal = wait_for_shutdown_signal().await?;
            tracing::info!(signal, "received shutdown signal; draining mgo daemon");
            let report = running.shutdown_with_report().await;
            tracing::info!(
                streams_stopped = report.streams_stopped,
                sessions_closed = report.sessions_closed,
                "mgo daemon shutdown complete"
            );
            Ok(0)
        }
        Commands::Doctor { strict } => {
            let report = doctor::run_doctor(&base).await;
            if as_json {
                println!("{}", serde_json::to_string_pretty(&report).unwrap());
            } else {
                println!("{}", report.format_human());
            }
            report.evaluate_strict_exit(strict)?;
            Ok(0)
        }
        Commands::Readiness { refresh, device } => {
            let report = fetch_readiness(&http, &base, refresh, as_json).await?;
            let report = match device {
                Some(ref dev_id) => filter_readiness_by_device(report, dev_id, as_json)?,
                None => report,
            };
            if as_json {
                println!("{}", serde_json::to_string_pretty(&report).unwrap());
            } else {
                print!("{}", format_readiness_human(&report));
            }
            Ok(readiness_exit_code(&report))
        }
        Commands::Verify {
            mock,
            serial,
            device,
            real_macos_scratch,
        } => {
            let report = verify::run_verify(mock, serial, device, real_macos_scratch).await?;
            if as_json {
                println!("{}", serde_json::to_string_pretty(&report).unwrap());
            } else {
                for c in &report.checks {
                    println!(
                        "[{}] {} — {}",
                        if c.passed { "PASS" } else { "FAIL" },
                        c.id,
                        c.detail
                    );
                }
                println!(
                    "verify passed={} is_mock={} duration_ms={} ws_p95_ms={}",
                    report.passed, report.is_mock, report.duration_ms, report.ws_active_p95_ms
                );
            }
            if !report.passed {
                return Err("verification failed".to_string());
            }
            Ok(0)
        }
        Commands::Devices => {
            let _ = send_and_emit(http.get(format!("{base}/api/v2/devices")), as_json).await?;
            Ok(0)
        }
        Commands::Sessions { cmd } => {
            match cmd {
                SessionCmd::List => {
                    let _ =
                        send_and_emit(http.get(format!("{base}/api/v2/sessions")), as_json).await?;
                }
                SessionCmd::Open { device } => {
                    let _ = send_and_emit(
                        http.post(format!("{base}/api/v2/sessions"))
                            .json(&json!({ "device_id": device })),
                        as_json,
                    )
                    .await?;
                }
                SessionCmd::Status { session } => {
                    let _ = send_and_emit(
                        http.get(format!("{base}/api/v2/sessions/{session}")),
                        as_json,
                    )
                    .await?;
                }
                SessionCmd::Close { session } => {
                    let _ = send_and_emit(
                        http.delete(format!("{base}/api/v2/sessions/{session}")),
                        as_json,
                    )
                    .await?;
                }
            }
            Ok(0)
        }
        Commands::Observe { session } => {
            let _ = send_and_emit(
                http.get(format!("{base}/api/v2/sessions/{session}/observe")),
                as_json,
            )
            .await?;
            Ok(0)
        }
        Commands::Action {
            session,
            operation_id,
            app_id,
            approval_token,
            kind,
        } => {
            let acq_resp = http
                .post(format!("{base}/api/v2/sessions/{session}/ai/acquire"))
                .json(&json!({ "actor": "mgo-cli" }))
                .send()
                .await
                .map_err(|e| e.to_string())?;
            if !acq_resp.status().is_success() {
                let status = acq_resp.status();
                let val: Value = acq_resp.json().await.unwrap_or_else(|_| json!({}));
                println!("{}", serde_json::to_string_pretty(&val).unwrap());
                return Err(format!("ai/acquire failed with HTTP {status}"));
            }
            let acquired: SessionView = acq_resp.json().await.map_err(|e| e.to_string())?;
            let lease_id = match acquired.owner {
                ControlOwner::Ai { lease_id, .. } => lease_id,
                _ => return Err("failed to acquire AI lease".to_string()),
            };
            let action = action_from_cmd(kind);
            let mut body = json!({
                "lease_id": lease_id,
                "expected_fence_epoch": acquired.fence_epoch,
                "operation_id": operation_id.unwrap_or_else(Uuid::new_v4),
                "action": action,
            });
            if let Some(app) = app_id {
                body["app_id"] = json!(app);
            }
            if let Some(tok_raw) = approval_token {
                let tok: ApprovalToken = serde_json::from_str(&tok_raw)
                    .map_err(|e| format!("invalid --approval-token JSON: {e}"))?;
                body["approval_token"] = json!(tok);
            }
            let _ = send_and_emit(
                http.post(format!("{base}/api/v2/sessions/{session}/ai/action"))
                    .json(&body),
                as_json,
            )
            .await?;
            Ok(0)
        }
        Commands::Approve {
            session,
            app_id,
            approver,
            ttl_ms,
            kind,
        } => {
            let action = action_from_cmd(kind);
            let mut body = json!({
                "action": action,
                "approver": approver,
            });
            if let Some(app) = app_id {
                body["app_id"] = json!(app);
            }
            if let Some(ttl) = ttl_ms {
                body["ttl_ms"] = json!(ttl);
            }
            let _ = send_and_emit(
                http.post(format!("{base}/api/v2/sessions/{session}/human/approve"))
                    .json(&body),
                as_json,
            )
            .await?;
            Ok(0)
        }
        Commands::Takeover { session, reason } => {
            let _ = send_and_emit(
                http.post(format!("{base}/api/v2/sessions/{session}/human/takeover"))
                    .json(&json!({ "reason": reason })),
                as_json,
            )
            .await?;
            Ok(0)
        }
        Commands::Release { session } => {
            let _ = send_and_emit(
                http.post(format!("{base}/api/v2/sessions/{session}/human/release")),
                as_json,
            )
            .await?;
            Ok(0)
        }
        Commands::Audit { session, limit } => {
            let mut url = format!("{base}/api/v2/audit");
            let mut qs = Vec::new();
            if let Some(sid) = session {
                qs.push(format!("session_id={sid}"));
            }
            if let Some(lim) = limit {
                qs.push(format!("limit={lim}"));
            }
            if !qs.is_empty() {
                url.push('?');
                url.push_str(&qs.join("&"));
            }
            let _ = send_and_emit(http.get(url), as_json).await?;
            Ok(0)
        }
        Commands::Stats => {
            let metrics = fetch_stats(&http, &base, as_json).await?;
            if as_json {
                println!("{}", serde_json::to_string_pretty(&metrics).unwrap());
            } else {
                print!("{}", format_stats_human(&metrics));
            }
            Ok(0)
        }
        Commands::Peer { cmd } => {
            let req = match cmd {
                PeerCmd::Discover => http.get(format!("{base}/api/v2/peer/discovered")),
                PeerCmd::Init {
                    peer_name,
                    base_url,
                    peer_id,
                } => http
                    .post(format!("{base}/api/v2/peer/pair/init"))
                    .json(&json!({
                        "peer_id": peer_id,
                        "peer_name": peer_name,
                        "base_url": base_url,
                        "platform": Platform::current_host(),
                    })),
                PeerCmd::Confirm { pairing_id, code } => http
                    .post(format!("{base}/api/v2/peer/pair/confirm"))
                    .json(&json!({ "pairing_id": pairing_id, "code": code })),
                PeerCmd::Authorize { peer_id } => http
                    .post(format!("{base}/api/v2/peer/authorize"))
                    .json(&json!({ "peer_id": peer_id, "scopes": ["observe", "control"] })),
                PeerCmd::List => http.get(format!("{base}/api/v2/peer/peers")),
                PeerCmd::Revoke { peer_id } => http
                    .post(format!("{base}/api/v2/peer/revoke"))
                    .json(&json!({ "peer_id": peer_id })),
            };
            let _ = send_and_emit(req, as_json).await?;
            Ok(0)
        }
        Commands::Mcp => mcp::run_mcp_server(base).await.map(|()| 0),
        Commands::Ui {
            spawn_daemon,
            mock,
            mock_devices,
            smoke_mock,
        } => launch_desktop_ui(&base, spawn_daemon, mock, mock_devices, smoke_mock).map(|()| 0),
    }
}

fn launch_desktop_ui(
    daemon_url: &str,
    spawn_daemon: bool,
    mock: bool,
    mock_devices: usize,
    smoke_mock: bool,
) -> Result<(), String> {
    let bin_name = if cfg!(windows) {
        "mgo-desktop.exe"
    } else {
        "mgo-desktop"
    };
    let bin_path = std::env::current_exe()
        .ok()
        .and_then(|p| p.parent().map(|dir| dir.join(bin_name)))
        .filter(|candidate| candidate.is_file())
        .unwrap_or_else(|| PathBuf::from(bin_name));

    let mut cmd = std::process::Command::new(&bin_path);
    cmd.arg("--daemon-url").arg(daemon_url);
    if spawn_daemon {
        cmd.arg("--spawn-daemon");
    }
    if mock {
        cmd.arg("--mock");
        cmd.arg("--mock-devices").arg(mock_devices.to_string());
    }
    if smoke_mock {
        cmd.arg("--smoke-mock");
        if !mock {
            cmd.arg("--mock-devices").arg(mock_devices.to_string());
        }
    }

    let status = cmd.status().map_err(|e| {
        format!(
            "failed to launch `{}` ({e}); build it with `cargo build -p mgo-desktop`",
            bin_path.display()
        )
    })?;
    if !status.success() {
        return Err(format!("mgo-desktop exited with status {status}"));
    }
    Ok(())
}

async fn fetch_readiness(
    http: &reqwest::Client,
    base: &str,
    refresh: bool,
    as_json: bool,
) -> Result<FleetReadinessReport, String> {
    let url = if refresh {
        format!("{base}/api/v2/readiness?refresh=true")
    } else {
        format!("{base}/api/v2/readiness")
    };
    let resp = http.get(&url).send().await.map_err(|e| {
        if as_json {
            println!("{}", json!({ "error": e.to_string() }));
        }
        e.to_string()
    })?;
    let status = resp.status();
    if !status.is_success() {
        let body = resp.text().await.unwrap_or_default();
        if as_json {
            println!(
                "{}",
                json!({ "error": format!("HTTP {status}"), "body": body })
            );
        }
        return Err(format!("daemon returned HTTP {status}"));
    }
    resp.json::<FleetReadinessReport>().await.map_err(|e| {
        if as_json {
            println!("{}", json!({ "error": e.to_string() }));
        }
        e.to_string()
    })
}

fn filter_readiness_by_device(
    report: FleetReadinessReport,
    device_id: &str,
    as_json: bool,
) -> Result<FleetReadinessReport, String> {
    let matched: Vec<_> = report
        .devices
        .into_iter()
        .filter(|d| d.device_id == device_id)
        .collect();
    if matched.is_empty() {
        let msg = format!("device `{device_id}` not found in readiness report");
        if as_json {
            println!("{}", json!({ "error": msg }));
        }
        return Err(msg);
    }
    Ok(FleetReadinessReport::from_devices(
        report.node_id,
        report.node_name,
        report.host_platform,
        report.generated_at_ms,
        report.is_mock,
        matched,
        Vec::new(),
    ))
}

/// Deterministic CLI exit code for `mgo readiness`:
/// - `0`: all discovered devices are strictly `Ready` (zero fake green).
/// - `2`: one or more devices require human action or are not yet ready.
fn readiness_exit_code(report: &FleetReadinessReport) -> i32 {
    if report.all_ready { 0 } else { 2 }
}

fn format_readiness_human(report: &FleetReadinessReport) -> String {
    let mut out = String::new();
    out.push_str(&format!(
        "mgo readiness — node={} ({:?}) ready={}/{} needs_human={}\n",
        report.node_name,
        report.host_platform,
        report.ready_device_count,
        report.total_device_count,
        report.needs_human_count,
    ));
    if let Some(next) = &report.next_step {
        out.push_str(&format!(
            "next_step: {} ({}) [who_acts={:?}]\n  -> {}\n",
            next.step_id, next.title, next.who_acts, next.instructions
        ));
    }
    if report.devices.is_empty() {
        out.push_str("\n(no devices discovered)\n");
        return out;
    }

    for dev in &report.devices {
        let status_badge = match dev.overall_status {
            OverallReadinessStatus::Ready => "[READY]".to_string(),
            OverallReadinessStatus::NeedsAttention { count } => {
                format!("[NEEDS ATTENTION: {count}]")
            }
            OverallReadinessStatus::InProgress => "[IN PROGRESS]".to_string(),
            OverallReadinessStatus::Offline => "[OFFLINE]".to_string(),
        };
        let os_note = dev
            .os_version
            .as_deref()
            .map(|v| format!(" os={v}"))
            .unwrap_or_default();
        out.push_str(&format!(
            "\n{} {} ({:?}{}) — {} ({}/{})\n",
            status_badge,
            dev.device_id,
            dev.platform,
            os_note,
            dev.device_name,
            dev.completed_required_count,
            dev.total_required_count,
        ));
        if dev.account_slot.required {
            out.push_str(&format!(
                "  account_slot: {} status={:?} account={}\n",
                dev.account_slot.isolation_key,
                dev.account_slot.status,
                dev.account_slot
                    .bound_account_label
                    .as_deref()
                    .unwrap_or("unbound"),
            ));
        }
        for step in &dev.steps {
            let tag = match step.status {
                StepStatus::Completed => "[OK]    ",
                StepStatus::InProgress => "[WAIT]  ",
                StepStatus::NeedsHuman => "[HUMAN] ",
                StepStatus::Failed => "[FAIL]  ",
                StepStatus::Unknown => "[?]     ",
            };
            let req_tag = if step.required { "" } else { " (optional)" };
            out.push_str(&format!(
                "  {tag} {:<30} {}{req_tag} [who={:?} stage={:?}]\n",
                step.id, step.title, step.who_acts, step.stage
            ));
            if !step.status.is_completed() {
                out.push_str(&format!("           guide: {}\n", step.instructions));
                if let Some(detail) = &step.detail {
                    out.push_str(&format!("           detail: {detail}\n"));
                }
            }
        }
    }
    out
}

async fn fetch_stats(
    http: &reqwest::Client,
    base: &str,
    as_json: bool,
) -> Result<DaemonMetrics, String> {
    let url = format!("{base}/api/v2/metrics");
    let resp = http.get(&url).send().await.map_err(|e| {
        if as_json {
            println!("{}", json!({ "error": e.to_string() }));
        }
        e.to_string()
    })?;
    let status = resp.status();
    if !status.is_success() {
        let body = resp.text().await.unwrap_or_default();
        if as_json {
            println!(
                "{}",
                json!({ "error": format!("HTTP {status}"), "body": body })
            );
        }
        return Err(format!("daemon returned HTTP {status}"));
    }
    resp.json::<DaemonMetrics>().await.map_err(|e| {
        if as_json {
            println!("{}", json!({ "error": e.to_string() }));
        }
        e.to_string()
    })
}

fn format_uptime_human(uptime_ms: u64) -> String {
    if uptime_ms < 1_000 {
        format!("{uptime_ms}ms")
    } else if uptime_ms < 60_000 {
        format!("{:.1}s", uptime_ms as f64 / 1_000.0)
    } else {
        let total_secs = uptime_ms / 1_000;
        let mins = total_secs / 60;
        let secs = total_secs % 60;
        if mins < 60 {
            format!("{mins}m {secs}s")
        } else {
            let hours = mins / 60;
            let rem_mins = mins % 60;
            format!("{hours}h {rem_mins}m {secs}s")
        }
    }
}

fn format_stats_human(metrics: &DaemonMetrics) -> String {
    let mode = if metrics.is_mock { "mock" } else { "live" };
    let uptime_str = if metrics.uptime_ms < 1_000 {
        format!("{}ms", metrics.uptime_ms)
    } else {
        format!(
            "{} ({}ms)",
            format_uptime_human(metrics.uptime_ms),
            metrics.uptime_ms
        )
    };
    let mut out = String::new();
    out.push_str(&format!(
        "mgo stats — uptime={} mode={} sessions={} ws_clients={} pending_approvals={}\n",
        uptime_str,
        mode,
        metrics.active_sessions,
        metrics.total_ws_mirror_clients,
        metrics.pending_approvals,
    ));
    out.push_str(&format!(
        "audit: current_file_bytes={} rotations={} total_entries={}\n",
        metrics.audit.current_file_bytes, metrics.audit.rotation_count, metrics.audit.total_entries,
    ));
    if metrics.sessions.is_empty() {
        out.push_str("\n(no active sessions)\n");
        return out;
    }

    let dev_width = metrics
        .sessions
        .iter()
        .map(|s| s.device_id.len())
        .max()
        .unwrap_or(6)
        .max("DEVICE".len());
    out.push('\n');
    out.push_str(&format!(
        "{:<8}  {:<dev_width$}  {:<6}  {:>5}  {:>11}  {:>7}  {:>6}  {:>6}  {:>15}\n",
        "SESSION",
        "DEVICE",
        "OWNER",
        "FENCE",
        "FRAMES_SENT",
        "DROPPED",
        "P50_MS",
        "P95_MS",
        "LAST_ACT_MS"
    ));
    for s in &metrics.sessions {
        let sid_short = &s.session_id.simple().to_string()[..8];
        out.push_str(&format!(
            "{:<8}  {:<dev_width$}  {:<6}  {:>5}  {:>11}  {:>7}  {:>6}  {:>6}  {:>15}\n",
            sid_short,
            s.device_id,
            s.owner_kind,
            s.fence_epoch,
            s.frames_sent,
            s.frames_dropped,
            s.ws_latency_p50_ms,
            s.ws_latency_p95_ms,
            s.last_activity_ms,
        ));
    }
    out
}

fn action_from_cmd(kind: ActionCmd) -> Action {
    match kind {
        ActionCmd::Tap { x, y } => Action::Tap { x, y },
        ActionCmd::Swipe {
            x1,
            y1,
            x2,
            y2,
            duration_ms,
        } => Action::Swipe {
            x1,
            y1,
            x2,
            y2,
            duration_ms,
        },
        ActionCmd::Key { key } => Action::Key { key },
        ActionCmd::Text { text } => Action::Text { text },
        ActionCmd::LaunchApp { app_id } => Action::LaunchApp { app_id },
        ActionCmd::Home => Action::Home,
        ActionCmd::Back => Action::Back,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use clap::error::ErrorKind;
    use mgo_core::{AuditMetrics, SessionMetrics};

    #[test]
    fn cli_parses_doctor_default_json_and_strict_flags() {
        let cli = Cli::try_parse_from(["mgo", "doctor"]).expect("parse doctor");
        assert!(!cli.json);
        assert!(matches!(cli.command, Commands::Doctor { strict: false }));

        let cli = Cli::try_parse_from(["mgo", "doctor", "--json"]).expect("parse doctor --json");
        assert!(cli.json);
        assert!(matches!(cli.command, Commands::Doctor { strict: false }));

        let cli = Cli::try_parse_from(["mgo", "doctor", "--json", "--strict"])
            .expect("parse doctor --json --strict");
        assert!(cli.json);
        assert!(matches!(cli.command, Commands::Doctor { strict: true }));

        let cli = Cli::try_parse_from([
            "mgo",
            "--daemon-url",
            "http://127.0.0.1:19999",
            "--json",
            "doctor",
            "--strict",
        ])
        .expect("parse global flags + doctor --strict");
        assert!(cli.json);
        assert_eq!(cli.daemon_url, "http://127.0.0.1:19999");
        assert!(matches!(cli.command, Commands::Doctor { strict: true }));
    }

    #[test]
    fn cli_parses_stats_flags_and_help() {
        let cli = Cli::try_parse_from(["mgo", "stats"]).expect("parse stats");
        assert!(!cli.json);
        assert!(matches!(cli.command, Commands::Stats));

        let cli = Cli::try_parse_from(["mgo", "stats", "--json"]).expect("parse stats --json");
        assert!(cli.json);
        assert!(matches!(cli.command, Commands::Stats));

        let cli = Cli::try_parse_from([
            "mgo",
            "--daemon-url",
            "http://127.0.0.1:18888",
            "--json",
            "stats",
        ])
        .expect("parse global flags + stats");
        assert!(cli.json);
        assert_eq!(cli.daemon_url, "http://127.0.0.1:18888");
        assert!(matches!(cli.command, Commands::Stats));

        let help_err = Cli::try_parse_from(["mgo", "stats", "--help"])
            .err()
            .expect("stats --help should exit via DisplayHelp");
        assert_eq!(help_err.kind(), ErrorKind::DisplayHelp);
    }

    #[test]
    fn format_stats_human_renders_summary_and_session_table() {
        let empty = DaemonMetrics {
            uptime_ms: 450,
            is_mock: false,
            active_sessions: 0,
            total_ws_mirror_clients: 0,
            pending_approvals: 0,
            audit: AuditMetrics {
                current_file_bytes: 0,
                rotation_count: 0,
                total_entries: 0,
            },
            sessions: Vec::new(),
        };
        let empty_text = format_stats_human(&empty);
        assert!(empty_text.contains("uptime=450ms"));
        assert!(empty_text.contains("mode=live"));
        assert!(empty_text.contains("(no active sessions)"));

        let sid = Uuid::new_v4();
        let populated = DaemonMetrics {
            uptime_ms: 65_000,
            is_mock: true,
            active_sessions: 1,
            total_ws_mirror_clients: 1,
            pending_approvals: 2,
            audit: AuditMetrics {
                current_file_bytes: 4096,
                rotation_count: 1,
                total_entries: 25,
            },
            sessions: vec![SessionMetrics {
                session_id: sid,
                device_id: "mock-android-01".to_string(),
                owner_kind: "ai".to_string(),
                fence_epoch: 3,
                frames_sent: 120,
                frames_dropped: 2,
                ws_latency_p50_ms: 5,
                ws_latency_p95_ms: 14,
                last_activity_ms: 1_700_000_000_123,
            }],
        };
        let table = format_stats_human(&populated);
        assert!(table.contains("uptime=1m 5s (65000ms)"));
        assert!(table.contains("mode=mock"));
        assert!(table.contains("pending_approvals=2"));
        assert!(table.contains("current_file_bytes=4096 rotations=1 total_entries=25"));
        assert!(table.contains("mock-android-01"));
        assert!(table.contains("FRAMES_SENT"));
        assert!(table.contains("120"));
    }

    #[tokio::test]
    async fn fetch_stats_reads_live_loopback_daemon_metrics() {
        let daemon = start_daemon(DaemonConfig {
            bind_addr: SocketAddr::from(([127, 0, 0, 1], 0)),
            mock: true,
            mock_devices: 2,
            node_id: Some("node-cli-stats".into()),
            node_name: "cli-stats".into(),
            ..Default::default()
        })
        .await
        .expect("start mock daemon");
        let base = daemon.base_url();
        let http = reqwest::Client::builder().no_proxy().build().unwrap();

        let opened: SessionView = http
            .post(format!("{base}/api/v2/sessions"))
            .json(&json!({ "device_id": "mock-android-01" }))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();

        let metrics = fetch_stats(&http, &base, false)
            .await
            .expect("fetch_stats ok");
        assert!(metrics.is_mock);
        assert_eq!(metrics.active_sessions, 1);
        assert_eq!(metrics.sessions.len(), 1);
        assert_eq!(metrics.sessions[0].session_id, opened.session_id);
        assert_eq!(metrics.sessions[0].device_id, "mock-android-01");
        assert_eq!(metrics.sessions[0].owner_kind, "idle");
        assert_eq!(metrics.sessions[0].fence_epoch, 1);

        daemon.shutdown().await;
    }

    #[test]
    fn cli_parses_readiness_flags_and_exit_codes() {
        let cli = Cli::try_parse_from(["mgo", "readiness"]).expect("parse readiness");
        assert!(!cli.json);
        assert!(matches!(
            cli.command,
            Commands::Readiness {
                refresh: false,
                device: None
            }
        ));

        let cli = Cli::try_parse_from([
            "mgo",
            "readiness",
            "--json",
            "--refresh",
            "--device",
            "ios:UDID-1",
        ])
        .expect("parse readiness --json --refresh --device");
        assert!(cli.json);
        assert!(matches!(
            cli.command,
            Commands::Readiness {
                refresh: true,
                device: Some(ref d)
            } if d == "ios:UDID-1"
        ));
    }

    #[tokio::test]
    async fn fetch_readiness_returns_exit_0_when_ready_and_exit_2_when_needs_human() {
        use mgo_core::{
            DesktopHostProbeInput, DeviceReadinessSummary, evaluate_desktop_dynamic_readiness,
        };

        // 1. Live mock daemon where all mock devices are ready -> exit code 0
        let daemon = start_daemon(DaemonConfig {
            bind_addr: SocketAddr::from(([127, 0, 0, 1], 0)),
            mock: true,
            mock_devices: 1,
            node_id: Some("node-cli-readiness".into()),
            node_name: "cli-readiness".into(),
            ..Default::default()
        })
        .await
        .expect("start mock daemon");
        let base = daemon.base_url();
        let http = reqwest::Client::builder().no_proxy().build().unwrap();

        let ready_report = fetch_readiness(&http, &base, false, false)
            .await
            .expect("fetch_readiness ok");
        assert!(ready_report.all_ready);
        assert_eq!(readiness_exit_code(&ready_report), 0);
        let human = format_readiness_human(&ready_report);
        assert!(human.contains("[READY]"));

        // Filtering unknown device returns Err (CLI exits 1)
        assert!(filter_readiness_by_device(ready_report, "android:NOPE", false).is_err());

        // 2. Report with NeedsHuman step -> exit code 2 + next_step & who_acts surfaced
        let needs_human_dev: DeviceReadinessSummary =
            evaluate_desktop_dynamic_readiness(&DesktopHostProbeInput {
                device_id: "desktop:macos-local".into(),
                device_name: "MacBook Pro".into(),
                platform: Platform::Macos,
                connection_state: mgo_core::ConnectionState::Unauthorized,
                accessibility_trusted: Some(false),
                screen_recording_granted: Some(true),
                detail: None,
                is_mock: false,
            });
        let blocked_report = FleetReadinessReport::from_devices(
            "node-test",
            "test-mac",
            Platform::Macos,
            1_750_000_000_000,
            false,
            vec![needs_human_dev],
            vec![],
        );
        assert!(!blocked_report.all_ready);
        assert_eq!(readiness_exit_code(&blocked_report), 2);
        assert_eq!(
            blocked_report
                .next_step
                .as_ref()
                .map(|s| s.step_id.as_str()),
            Some("desktop_macos_accessibility")
        );
        assert_eq!(blocked_report.who_acts, Some(mgo_core::StepActor::Human));
        let blocked_human = format_readiness_human(&blocked_report);
        assert!(blocked_human.contains("[NEEDS ATTENTION:"));
        assert!(blocked_human.contains("desktop_macos_accessibility"));

        daemon.shutdown().await;
    }
}
