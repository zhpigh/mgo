use mgo_protocol::{Request, Response};
use std::{
    env,
    io::{self, BufRead, BufReader},
    net::{SocketAddr, TcpStream},
    time::Duration,
};
use thiserror::Error;

const MAX_RESPONSE_BYTES: usize = 1024 * 1024;

fn read_response_limited<R: BufRead>(reader: &mut R, max: usize) -> io::Result<Option<String>> {
    let mut line = Vec::with_capacity(max.min(8 * 1024));
    loop {
        let available = reader.fill_buf()?;
        if available.is_empty() {
            return if line.is_empty() {
                Ok(None)
            } else {
                Err(io::Error::new(
                    io::ErrorKind::UnexpectedEof,
                    "incomplete response",
                ))
            };
        }
        let newline = available.iter().position(|byte| *byte == b'\n');
        let needed = newline.map_or(available.len(), |index| index + 1);
        if line.len() + needed > max {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "response too large",
            ));
        }
        line.extend_from_slice(&available[..needed]);
        reader.consume(needed);
        if newline.is_some() {
            return String::from_utf8(line)
                .map(Some)
                .map_err(|_| io::Error::new(io::ErrorKind::InvalidData, "response utf8"));
        }
    }
}

#[derive(Debug, Error)]
pub enum ClientError {
    #[error("daemon transport failed: {0}")]
    Io(#[from] io::Error),
    #[error("daemon returned an invalid response")]
    InvalidResponse,
    #[error("invalid daemon address: {0}")]
    InvalidAddress(String),
}

#[derive(Clone, Debug)]
pub struct DaemonClient {
    addr: SocketAddr,
    timeout: Duration,
}

impl Default for DaemonClient {
    fn default() -> Self {
        Self::from_env()
    }
}

impl DaemonClient {
    pub fn new(addr: SocketAddr) -> Self {
        Self {
            addr,
            timeout: Duration::from_secs(3),
        }
    }

    pub fn from_env() -> Self {
        let raw = env::var("MGO_DAEMON_ADDR").unwrap_or_else(|_| "127.0.0.1:8787".into());
        match raw.parse::<SocketAddr>() {
            Ok(addr) => Self::new(addr),
            Err(_) => {
                eprintln!("invalid MGO_DAEMON_ADDR; expected loopback IP:port");
                std::process::exit(3);
            }
        }
    }

    pub fn address(&self) -> SocketAddr {
        self.addr
    }

    pub fn request(&self, request: &Request) -> Result<Response, ClientError> {
        let mut stream = TcpStream::connect_timeout(&self.addr, self.timeout)?;
        stream.set_read_timeout(Some(self.timeout))?;
        stream.set_write_timeout(Some(self.timeout))?;
        let mut wire = serde_json::to_vec(request).map_err(|_| ClientError::InvalidResponse)?;
        wire.push(b'\n');
        std::io::Write::write_all(&mut stream, &wire)?;
        std::io::Write::flush(&mut stream)?;

        let mut reader = BufReader::new(stream);
        let line = match read_response_limited(&mut reader, MAX_RESPONSE_BYTES) {
            Ok(Some(line)) => line,
            Ok(None) => return Err(ClientError::InvalidResponse),
            Err(error) if error.kind() == io::ErrorKind::InvalidData => {
                return Err(ClientError::InvalidResponse);
            }
            Err(error) => return Err(ClientError::Io(error)),
        };
        serde_json::from_str(&line).map_err(|_| ClientError::InvalidResponse)
    }
}
