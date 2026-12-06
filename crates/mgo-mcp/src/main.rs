use mgo_client::DaemonClient;
use mgo_mcp::{
    McpServer,
    desktop::{DesktopMcpServer, DesktopTcpTransportFactory},
    phase1::Phase1McpServer,
    phase1::TcpTransportFactory,
};
use std::io::{self, BufRead, Read, Write};

const MAX_MESSAGE_BYTES: usize = 1024 * 1024;

fn main() {
    // The Phase 1 and desktop surfaces are opt-in. The legacy mock server stays
    // the default so existing deployments keep their twelve tools and framing.
    if std::env::args().nth(1).as_deref() == Some("--phase1") {
        run_phase1();
        return;
    }
    if std::env::args().nth(1).as_deref() == Some("--desktop") {
        run_desktop();
        return;
    }
    let stdin = io::stdin();
    let mut reader = stdin.lock();
    let mut writer = io::BufWriter::new(io::stdout().lock());
    let mut server = McpServer::new(DaemonClient::from_env());
    loop {
        let mut line = String::new();
        match reader
            .by_ref()
            .take((MAX_MESSAGE_BYTES + 1) as u64)
            .read_line(&mut line)
        {
            Ok(0) => return,
            Ok(_) => {}
            Err(error) => {
                eprintln!("mgo-mcp stdin error: {error}");
                std::process::exit(3);
            }
        }
        if line.len() > MAX_MESSAGE_BYTES {
            eprintln!("mgo-mcp message too large");
            std::process::exit(3);
        }
        if let Some(response) = server.handle_line(&line)
            && writeln!(writer, "{response}")
                .and_then(|_| writer.flush())
                .is_err()
        {
            return;
        }
    }
}

/// Serve the additive desktop tool set over the same stdio JSON-RPC framing.
///
/// The transport address comes from `MGO_DESKTOP_API_ADDR` and must be
/// loopback. When it is absent the surface fails closed instead of reaching the
/// phone API or the legacy mock daemon.
fn run_desktop() {
    let stdin = io::stdin();
    let mut reader = stdin.lock();
    let mut writer = io::BufWriter::new(io::stdout().lock());
    let mut server = DesktopMcpServer::new(DesktopTcpTransportFactory::from_env());
    loop {
        let mut line = String::new();
        match reader
            .by_ref()
            .take((MAX_MESSAGE_BYTES + 1) as u64)
            .read_line(&mut line)
        {
            Ok(0) => return,
            Ok(_) => {}
            Err(error) => {
                eprintln!("mgo-mcp stdin error: {error}");
                std::process::exit(3);
            }
        }
        if line.len() > MAX_MESSAGE_BYTES {
            eprintln!("mgo-mcp message too large");
            std::process::exit(3);
        }
        if let Some(response) = server.handle_line(&line)
            && writeln!(writer, "{response}")
                .and_then(|_| writer.flush())
                .is_err()
        {
            return;
        }
    }
}

/// Serve the additive Phase 1 tool set over the same stdio JSON-RPC framing.
///
/// The transport address comes from `MGO_PHONE_API_ADDR`. When it is absent the
/// surface fails closed with a `not_sent` backend error instead of guessing an
/// address or reaching the legacy mock daemon.
fn run_phase1() {
    let stdin = io::stdin();
    let mut reader = stdin.lock();
    let mut writer = io::BufWriter::new(io::stdout().lock());
    let mut server = Phase1McpServer::new(TcpTransportFactory::from_env());
    loop {
        let mut line = String::new();
        match reader
            .by_ref()
            .take((MAX_MESSAGE_BYTES + 1) as u64)
            .read_line(&mut line)
        {
            Ok(0) => return,
            Ok(_) => {}
            Err(error) => {
                eprintln!("mgo-mcp stdin error: {error}");
                std::process::exit(3);
            }
        }
        if line.len() > MAX_MESSAGE_BYTES {
            eprintln!("mgo-mcp message too large");
            std::process::exit(3);
        }
        if let Some(response) = server.handle_line(&line)
            && writeln!(writer, "{response}")
                .and_then(|_| writer.flush())
                .is_err()
        {
            return;
        }
    }
}
