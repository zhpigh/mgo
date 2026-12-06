//! Loopback TCP framing for the daemon-local desktop API.
//!
//! The daemon binds a loopback listener explicitly. The client opts in through
//! `MGO_DESKTOP_API_ADDR`. There is no default listener and no fallback to the
//! phone listener. Each connection carries newline-delimited JSON and exactly
//! one JSON reply per request line.

use std::{
    io::{BufRead, BufReader, Read, Write},
    net::{TcpListener, TcpStream},
    sync::Arc,
    time::Duration,
};

use mgo_desktop_runtime::api::{
    DesktopApiServer, MAX_DESKTOP_API_REQUEST_BYTES, MAX_DESKTOP_API_TIMEOUT_MS,
};

/// Serve the desktop API until the listener errors.
pub fn serve(listener: TcpListener, server: Arc<DesktopApiServer>) -> std::io::Result<()> {
    for stream in listener.incoming() {
        let stream = stream?;
        let server = server.clone();
        std::thread::spawn(move || {
            let _ = handle_connection(stream, &server);
        });
    }
    Ok(())
}

/// Handle one connection. Returns after the peer closes or sends an oversized
/// line (the connection is then closed without draining the rest).
pub fn handle_connection(stream: TcpStream, server: &DesktopApiServer) -> std::io::Result<()> {
    stream.set_read_timeout(Some(Duration::from_millis(
        MAX_DESKTOP_API_TIMEOUT_MS + 1_000,
    )))?;
    stream.set_write_timeout(Some(Duration::from_millis(MAX_DESKTOP_API_TIMEOUT_MS)))?;
    let mut reader = BufReader::new(stream.try_clone()?);
    let mut writer = stream;
    let mut line = Vec::new();
    loop {
        line.clear();
        let mut limited = (&mut reader).take((MAX_DESKTOP_API_REQUEST_BYTES + 1) as u64);
        let read = limited.read_until(b'\n', &mut line)?;
        if read == 0 {
            return Ok(());
        }
        let response = server.handle_bytes(&line);
        writer.write_all(response.as_bytes())?;
        writer.write_all(b"\n")?;
        writer.flush()?;
        if line.len() > MAX_DESKTOP_API_REQUEST_BYTES {
            // The rest of the oversized line was not drained. Close rather than
            // reinterpret its tail as a new request.
            return Ok(());
        }
    }
}
