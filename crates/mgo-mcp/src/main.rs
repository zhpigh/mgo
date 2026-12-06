use mgo_client::DaemonClient;
use mgo_mcp::McpServer;
use std::io::{self, BufRead, Read, Write};

const MAX_MESSAGE_BYTES: usize = 1024 * 1024;

fn main() {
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
