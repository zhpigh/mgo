use mgo_daemon::{DaemonConfig, start_daemon, wait_for_shutdown_signal};
use std::net::SocketAddr;
use std::path::PathBuf;
use tracing_subscriber::EnvFilter;

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    tracing_subscriber::fmt()
        .with_env_filter(EnvFilter::from_default_env().add_directive("mgo=info".parse()?))
        .init();

    let mut cfg = DaemonConfig::default();
    let mut args = std::env::args().skip(1);
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--bind" => {
                if let Some(val) = args.next() {
                    cfg.bind_addr = val.parse::<SocketAddr>()?;
                }
            }
            "--mock" => cfg.mock = true,
            "--mock-devices" => {
                if let Some(val) = args.next() {
                    cfg.mock_devices = val.parse::<usize>()?;
                }
            }
            "--node-name" => {
                if let Some(val) = args.next() {
                    cfg.node_name = val;
                }
            }
            "--audit-path" => {
                if let Some(val) = args.next() {
                    cfg.audit_path = Some(PathBuf::from(val));
                }
            }
            "--peer-bind" => {
                if let Some(val) = args.next() {
                    cfg.peer_bind_addr = Some(val.parse::<SocketAddr>()?);
                }
            }
            "--no-lan-discovery" => cfg.disable_lan_discovery = true,
            other => {
                return Err(format!("unknown argument: {other}").into());
            }
        }
    }

    let running = start_daemon(cfg).await?;
    println!("mgo-daemon listening on {}", running.base_url());
    let signal = wait_for_shutdown_signal().await?;
    tracing::info!(signal, "received shutdown signal; stopping mgo-daemon");
    running.shutdown().await;
    Ok(())
}
