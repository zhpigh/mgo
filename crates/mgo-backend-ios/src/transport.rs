//! The injected byte-stream seam between the iPhone transport layers and the
//! device-facing socket.
//!
//! `PortForward` is the seam that makes the WDA request/response path testable
//! with no device attached: [`crate::wda::WdaClient`] and
//! [`crate::lockdown::LockdownClient`] only ever ask the seam for a connected
//! duplex stream. The real implementation is
//! [`crate::usbmux::UsbmuxClient`], which performs the documented usbmux
//! `Connect` request. Tests inject [`LoopbackPortForward`] and a loopback
//! server instead.
//!
//! Every socket failure is classified: a refused connection is
//! `CapabilityUnavailable` (the device-side port is not listening), an expired
//! deadline is `Timeout`, a missing or reset transport is
//! `TransportDisconnected`, and a permission failure is `PermissionDenied`.
//! Nothing here silently succeeds.

use std::{
    io::{Cursor, Read, Write},
    net::{SocketAddr, TcpStream},
    time::Duration,
};

use crate::IosError;

#[cfg(unix)]
use std::os::unix::net::UnixStream;

/// A connected byte stream to one device port.
///
/// The blanket implementations below cover the real sockets and an in-memory
/// cursor used by the deterministic HTTP codec regressions.
pub trait Duplex: Read + Write + Send {
    /// Apply the deadline to subsequent reads and writes.
    fn set_timeouts(&mut self, timeout: Duration) -> Result<(), IosError>;
}

impl Duplex for TcpStream {
    fn set_timeouts(&mut self, timeout: Duration) -> Result<(), IosError> {
        self.set_read_timeout(Some(timeout))
            .map_err(|_| IosError::BackendFailed)?;
        self.set_write_timeout(Some(timeout))
            .map_err(|_| IosError::BackendFailed)
    }
}

#[cfg(unix)]
impl Duplex for UnixStream {
    fn set_timeouts(&mut self, timeout: Duration) -> Result<(), IosError> {
        self.set_read_timeout(Some(timeout))
            .map_err(|_| IosError::BackendFailed)?;
        self.set_write_timeout(Some(timeout))
            .map_err(|_| IosError::BackendFailed)
    }
}

impl Duplex for Cursor<Vec<u8>> {
    fn set_timeouts(&mut self, _: Duration) -> Result<(), IosError> {
        Ok(())
    }
}

/// Opens a raw byte stream to `port` on `device_id`.
///
/// The implementation owns all device addressing. Callers never see a socket
/// path, a usbmux device number, or a local forwarded port.
pub trait PortForward: Send + Sync + 'static {
    fn open(
        &self,
        device_id: &str,
        port: u16,
        timeout: Duration,
    ) -> Result<Box<dyn Duplex>, IosError>;
}

/// Loopback implementation used by the deterministic WDA and adapter tests.
///
/// It ignores the device and port and connects to one local address. It is
/// never reachable from [`crate::native::NativeIosAdapter::new`]; a caller has
/// to inject it explicitly.
#[derive(Debug, Clone)]
pub struct LoopbackPortForward {
    address: SocketAddr,
}

impl LoopbackPortForward {
    pub fn new(address: SocketAddr) -> Self {
        Self { address }
    }

    pub fn address(&self) -> SocketAddr {
        self.address
    }
}

impl PortForward for LoopbackPortForward {
    fn open(
        &self,
        _device_id: &str,
        _port: u16,
        timeout: Duration,
    ) -> Result<Box<dyn Duplex>, IosError> {
        if timeout.is_zero() {
            return Err(IosError::InvalidRequest);
        }
        let mut stream =
            TcpStream::connect_timeout(&self.address, timeout).map_err(map_connect_error)?;
        stream.set_timeouts(timeout)?;
        Ok(Box::new(stream))
    }
}

/// Map a socket read/write failure to the honest transport error.
pub(crate) fn map_io_error(error: std::io::Error) -> IosError {
    match error.kind() {
        std::io::ErrorKind::TimedOut | std::io::ErrorKind::WouldBlock => IosError::Timeout,
        std::io::ErrorKind::PermissionDenied => IosError::PermissionDenied,
        std::io::ErrorKind::UnexpectedEof
        | std::io::ErrorKind::ConnectionReset
        | std::io::ErrorKind::ConnectionAborted
        | std::io::ErrorKind::BrokenPipe
        | std::io::ErrorKind::NotConnected => IosError::TransportDisconnected,
        _ => IosError::BackendFailed,
    }
}

/// Map a failed connection attempt to the honest transport error.
pub(crate) fn map_connect_error(error: std::io::Error) -> IosError {
    match error.kind() {
        std::io::ErrorKind::PermissionDenied => IosError::PermissionDenied,
        std::io::ErrorKind::TimedOut | std::io::ErrorKind::WouldBlock => IosError::Timeout,
        std::io::ErrorKind::AddrNotAvailable | std::io::ErrorKind::NotFound => {
            IosError::TransportDisconnected
        }
        // A listener that is absent or not accepting is a missing capability,
        // not a protocol error and never a silent success.
        std::io::ErrorKind::ConnectionRefused => IosError::CapabilityUnavailable,
        _ => IosError::TransportDisconnected,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn refused_connection_is_capability_unavailable() {
        // Bind and immediately drop a listener so the address is almost
        // certainly refused. The classification is what is under test.
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let address = listener.local_addr().unwrap();
        drop(listener);
        let forward = LoopbackPortForward::new(address);
        assert_eq!(
            forward.open("device", 1, Duration::from_millis(200)).err(),
            Some(IosError::CapabilityUnavailable)
        );
    }

    #[test]
    fn zero_timeout_is_refused() {
        let forward = LoopbackPortForward::new("127.0.0.1:9".parse().unwrap());
        assert_eq!(
            forward.open("device", 1, Duration::ZERO).err(),
            Some(IosError::InvalidRequest)
        );
    }
}
