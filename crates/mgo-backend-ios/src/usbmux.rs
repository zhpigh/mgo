//! A usbmux client speaking the documented plist protocol over the local
//! usbmuxd socket.
//!
//! The documented frame is a 16-byte little-endian header followed by an XML
//! plist payload:
//!
//! ```text
//! length  u32  total frame length, including this header
//! version u32  protocol version (1)
//! message u32  message type (8 = plist, 0 = result)
//! tag     u32  echoed by the daemon
//! ```
//!
//! This module implements `ListDevices` and `Connect`. A successful `Connect`
//! returns the raw stream to the device port and never emulates it; the caller
//! speaks the device's own protocol (lockdown on 62078, WDA on 8100) over that
//! stream.
//!
//! The socket path is injectable so the framing, enumeration, connection and
//! error paths can be driven against a fake in-process usbmuxd with no device
//! attached.

use std::{
    collections::BTreeMap,
    path::{Path, PathBuf},
    sync::Mutex,
    time::Duration,
};

// The usbmux wire protocol runs over a Unix-domain socket. Its codec, its
// socket-tag counter and the plist encoding they carry are only reachable
// from the `cfg(unix)` request path, so on a non-Unix target they are dead
// code. They are gated with that path rather than left to fail a
// `-D warnings` clippy run.
#[cfg(unix)]
use std::{
    io::{Read, Write},
    sync::atomic::{AtomicU32, Ordering},
};

use crate::{
    IosError,
    plist::Plist,
    transport::PortForward,
};

#[cfg(unix)]
use crate::{
    plist,
    transport::map_io_error,
};


/// The documented default usbmuxd socket on macOS and Linux.
pub const DEFAULT_USBMUX_SOCKET: &str = "/var/run/usbmuxd";
/// The documented lockdown port on an iPhone.
pub const LOCKDOWN_PORT: u16 = 62078;
/// The conventional WDA HTTP port on the device.
pub const WDA_PORT: u16 = 8100;

// The usbmux wire protocol runs over a Unix-domain socket, so these
// constants are only reachable from the `cfg(unix)` request path. On a
// non-Unix target they are dead code, so they are gated with it rather than
// left to fail a `-D warnings` clippy run.
#[cfg(unix)]
const HEADER_BYTES: usize = 16;
#[cfg(unix)]
const PROTOCOL_VERSION: u32 = 1;
#[cfg(unix)]
const MESSAGE_RESULT: u32 = 0;
#[cfg(unix)]
const MESSAGE_PLIST: u32 = 8;
#[cfg(unix)]
const MAX_PAYLOAD_BYTES: usize = 4 * 1024 * 1024;
const CLIENT_VERSION: &str = "mgo-ios/0.1";
const PROGRAM_NAME: &str = "mgo-ios";

/// One device reported by the usbmux daemon.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UsbmuxDevice {
    /// The numeric usbmux device identifier used by `Connect`.
    pub device_id: u32,
    /// The device UDID reported by usbmuxd, if present.
    pub serial: String,
    /// `USB` or `Network`, as reported by usbmuxd.
    pub connection_type: String,
    /// USB product id reported by usbmuxd, if present.
    pub product_id: u32,
    /// A human-readable name when the daemon exposes one.
    pub device_name: Option<String>,
}

impl UsbmuxDevice {
    /// A stable identifier that survives a daemon restart.
    ///
    /// The UDID is preferred. A device that reports no serial falls back to the
    /// numeric identifier, which is only stable for the current daemon
    /// lifetime.
    pub fn stable_id(&self) -> String {
        if self.serial.is_empty() {
            format!("usbmux-{}", self.device_id)
        } else {
            self.serial.clone()
        }
    }

    /// A display name that never substitutes for the stable device id.
    pub fn display_name(&self) -> String {
        self.device_name
            .as_deref()
            .filter(|name| !name.is_empty())
            .unwrap_or("iPhone")
            .to_string()
    }
}

/// Device enumeration, split out so the adapter can be tested without a
/// usbmuxd socket.
pub trait DeviceDiscovery: Send + Sync + 'static {
    fn list_devices(&self, timeout: Duration) -> Result<Vec<UsbmuxDevice>, IosError>;
}

/// A client for the local usbmuxd socket.
pub struct UsbmuxClient {
    socket_path: PathBuf,
    #[cfg(unix)]
    tag: AtomicU32,
    device_numbers: Mutex<BTreeMap<String, u32>>,
}

impl Default for UsbmuxClient {
    fn default() -> Self {
        Self::new(DEFAULT_USBMUX_SOCKET)
    }
}

impl UsbmuxClient {
    pub fn new(socket_path: impl Into<PathBuf>) -> Self {
        Self {
            socket_path: socket_path.into(),
            #[cfg(unix)]
            tag: AtomicU32::new(1),
            device_numbers: Mutex::new(BTreeMap::new()),
        }
    }

    pub fn socket_path(&self) -> &Path {
        &self.socket_path
    }

    #[cfg(unix)]
    fn next_tag(&self) -> u32 {
        // Tags are opaque to usbmuxd; keep them non-zero and bounded.
        let tag = self.tag.fetch_add(1, Ordering::SeqCst);
        if tag == u32::MAX { 1 } else { tag }
    }

    /// Enumerate attached devices.
    ///
    /// The documented `ListDevices` request is a plist dictionary with a
    /// `MessageType` key. The response carries a `DeviceList` array.
    pub fn list_devices(&self, timeout: Duration) -> Result<Vec<UsbmuxDevice>, IosError> {
        if timeout.is_zero() {
            return Err(IosError::InvalidRequest);
        }
        let request = Plist::dict([
            ("ClientVersionString", Plist::string(CLIENT_VERSION)),
            ("MessageType", Plist::string("ListDevices")),
            ("ProgName", Plist::string(PROGRAM_NAME)),
        ]);
        let response = self.request(&request, timeout)?;
        let mut devices = Vec::new();
        if let Some(list) = response.get("DeviceList").and_then(Plist::as_array) {
            for entry in list {
                let Some(dict) = entry.as_dict() else {
                    continue;
                };
                let message_type = dict
                    .get("MessageType")
                    .and_then(Plist::as_str)
                    .unwrap_or("Attached");
                if message_type == "Detached" {
                    continue;
                }
                let Some(raw_id) = dict.get("DeviceID").and_then(Plist::as_i64) else {
                    continue;
                };
                let device_id = u32::try_from(raw_id).map_err(|_| IosError::InvalidData)?;
                let properties = dict.get("Properties").and_then(Plist::as_dict);
                let serial = properties
                    .and_then(|map| map.get("SerialNumber"))
                    .and_then(Plist::as_str)
                    .unwrap_or_default()
                    .to_string();
                let connection_type = properties
                    .and_then(|map| map.get("ConnectionType"))
                    .and_then(Plist::as_str)
                    .unwrap_or("USB")
                    .to_string();
                let product_id = properties
                    .and_then(|map| map.get("ProductID"))
                    .and_then(Plist::as_i64)
                    .and_then(|value| u32::try_from(value).ok())
                    .unwrap_or(0);
                let device_name = properties
                    .and_then(|map| map.get("DeviceName"))
                    .and_then(Plist::as_str)
                    .map(str::to_string);
                devices.push(UsbmuxDevice {
                    device_id,
                    serial,
                    connection_type,
                    product_id,
                    device_name,
                });
            }
        }
        let mut cache = self
            .device_numbers
            .lock()
            .map_err(|_| IosError::BackendFailed)?;
        cache.clear();
        for device in &devices {
            cache.insert(device.stable_id(), device.device_id);
        }
        Ok(devices)
    }

    /// Resolve a stable device id to the numeric usbmux id.
    #[cfg(unix)]
    fn resolve_device(&self, device_id: &str, timeout: Duration) -> Result<u32, IosError> {
        {
            let cache = self
                .device_numbers
                .lock()
                .map_err(|_| IosError::BackendFailed)?;
            if let Some(number) = cache.get(device_id).copied() {
                return Ok(number);
            }
        }
        let devices = self.list_devices(timeout)?;
        devices
            .into_iter()
            .find(|device| device.stable_id() == device_id)
            .map(|device| device.device_id)
            .ok_or(IosError::TransportDisconnected)
    }

    /// Open the documented `Connect` request to a device port.
    ///
    /// A successful response leaves the stream positioned at the device's own
    /// protocol; the 16-byte header and its plist result have already been
    /// consumed and validated.
    #[cfg(unix)]
    pub fn connect_port(
        &self,
        device_id: &str,
        port: u16,
        timeout: Duration,
    ) -> Result<std::os::unix::net::UnixStream, IosError> {
        if timeout.is_zero() || port == 0 || device_id.is_empty() {
            return Err(IosError::InvalidRequest);
        }
        let number = self.resolve_device(device_id, timeout)?;
        let mut stream = self.open_socket(timeout)?;
        let tag = self.next_tag();
        let request = Plist::dict([
            ("ClientVersionString", Plist::string(CLIENT_VERSION)),
            ("DeviceID", Plist::integer(i64::from(number))),
            ("MessageType", Plist::string("Connect")),
            // The documented field is the port in network byte order.
            ("PortNumber", Plist::integer(i64::from(port.to_be()))),
            ("ProgName", Plist::string(PROGRAM_NAME)),
        ]);
        write_frame(&mut stream, MESSAGE_PLIST, tag, &plist::encode(&request))?;
        let (message, _tag, payload) = read_frame(&mut stream)?;
        if message != MESSAGE_RESULT && message != MESSAGE_PLIST {
            return Err(IosError::InvalidData);
        }
        let result = if payload.is_empty() {
            Plist::empty_dict()
        } else {
            plist::decode(&payload)?
        };
        let number = result.get("Number").and_then(Plist::as_i64).unwrap_or(0);
        if number != 0 {
            return Err(map_result_code(number));
        }
        Ok(stream)
    }

    #[cfg(not(unix))]
    pub fn connect_port(
        &self,
        _device_id: &str,
        _port: u16,
        _timeout: Duration,
    ) -> Result<(), IosError> {
        Err(IosError::Unsupported)
    }

    #[cfg(unix)]
    fn open_socket(&self, timeout: Duration) -> Result<std::os::unix::net::UnixStream, IosError> {
        use std::os::unix::net::UnixStream;
        let stream =
            UnixStream::connect(&self.socket_path).map_err(|error| match error.kind() {
                std::io::ErrorKind::PermissionDenied => IosError::PermissionDenied,
                std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut => IosError::Timeout,
                _ => IosError::TransportDisconnected,
            })?;
        stream
            .set_read_timeout(Some(timeout))
            .map_err(|_| IosError::BackendFailed)?;
        stream
            .set_write_timeout(Some(timeout))
            .map_err(|_| IosError::BackendFailed)?;
        Ok(stream)
    }

    #[cfg(unix)]
    fn request(&self, request: &Plist, timeout: Duration) -> Result<Plist, IosError> {
        let mut stream = self.open_socket(timeout)?;
        let tag = self.next_tag();
        write_frame(&mut stream, MESSAGE_PLIST, tag, &plist::encode(request))?;
        let (message, _tag, payload) = read_frame(&mut stream)?;
        if message == MESSAGE_RESULT {
            let result = if payload.is_empty() {
                Plist::empty_dict()
            } else {
                plist::decode(&payload)?
            };
            let number = result.get("Number").and_then(Plist::as_i64).unwrap_or(0);
            if number != 0 {
                return Err(map_result_code(number));
            }
            return Ok(result);
        }
        if message != MESSAGE_PLIST {
            return Err(IosError::InvalidData);
        }
        if payload.is_empty() {
            return Err(IosError::InvalidData);
        }
        plist::decode(&payload)
    }

    #[cfg(not(unix))]
    fn request(&self, _request: &Plist, _timeout: Duration) -> Result<Plist, IosError> {
        Err(IosError::Unsupported)
    }
}

impl DeviceDiscovery for UsbmuxClient {
    fn list_devices(&self, timeout: Duration) -> Result<Vec<UsbmuxDevice>, IosError> {
        UsbmuxClient::list_devices(self, timeout)
    }
}

impl PortForward for UsbmuxClient {
    fn open(
        &self,
        device_id: &str,
        port: u16,
        timeout: Duration,
    ) -> Result<Box<dyn crate::transport::Duplex>, IosError> {
        #[cfg(unix)]
        {
            let stream = self.connect_port(device_id, port, timeout)?;
            Ok(Box::new(stream))
        }
        #[cfg(not(unix))]
        {
            let _ = (device_id, port, timeout);
            Err(IosError::Unsupported)
        }
    }
}

#[cfg(unix)]
fn write_frame(
    stream: &mut impl Write,
    message: u32,
    tag: u32,
    payload: &[u8],
) -> Result<(), IosError> {
    if payload.len() > MAX_PAYLOAD_BYTES {
        return Err(IosError::InvalidRequest);
    }
    let length = HEADER_BYTES + payload.len();
    let mut frame = Vec::with_capacity(length);
    frame.extend_from_slice(&(length as u32).to_le_bytes());
    frame.extend_from_slice(&PROTOCOL_VERSION.to_le_bytes());
    frame.extend_from_slice(&message.to_le_bytes());
    frame.extend_from_slice(&tag.to_le_bytes());
    frame.extend_from_slice(payload);
    stream.write_all(&frame).map_err(map_io_error)?;
    stream.flush().map_err(map_io_error)
}

#[cfg(unix)]
fn read_frame(stream: &mut impl Read) -> Result<(u32, u32, Vec<u8>), IosError> {
    let mut header = [0u8; HEADER_BYTES];
    stream.read_exact(&mut header).map_err(map_io_error)?;
    let length = u32::from_le_bytes(header[0..4].try_into().expect("four bytes"));
    let version = u32::from_le_bytes(header[4..8].try_into().expect("four bytes"));
    let message = u32::from_le_bytes(header[8..12].try_into().expect("four bytes"));
    let tag = u32::from_le_bytes(header[12..16].try_into().expect("four bytes"));
    if version != PROTOCOL_VERSION {
        return Err(IosError::VersionIncompatible);
    }
    let length = length as usize;
    if !(HEADER_BYTES..=HEADER_BYTES + MAX_PAYLOAD_BYTES).contains(&length) {
        return Err(IosError::InvalidData);
    }
    let mut payload = vec![0u8; length - HEADER_BYTES];
    stream.read_exact(&mut payload).map_err(map_io_error)?;
    Ok((message, tag, payload))
}

/// Map the documented usbmux result numbers to honest errors.
#[cfg(unix)]
pub(crate) fn map_result_code(number: i64) -> IosError {
    match number {
        0 => IosError::BackendFailed, // callers only map non-zero results
        1 => IosError::Unsupported,
        // BADDEV / NO_DEVICE
        2 | 5 => IosError::TransportDisconnected,
        // CONNREFUSED: the device-side port is not listening.
        3 => IosError::CapabilityUnavailable,
        4 => IosError::VersionIncompatible,
        _ => IosError::BackendFailed,
    }
}

#[cfg(test)]
mod tests {
    use std::{
        io::Write,
        sync::mpsc,
        thread,
        time::{Duration, Instant},
    };

    use super::*;

    #[cfg(unix)]
    use std::os::unix::net::UnixListener;

    fn device_entry(id: u32, serial: &str, connection: &str) -> Plist {
        Plist::dict([
            ("DeviceID", Plist::integer(i64::from(id))),
            ("MessageType", Plist::string("Attached")),
            (
                "Properties",
                Plist::dict([
                    ("ConnectionType", Plist::string(connection)),
                    ("ProductID", Plist::integer(4776)),
                    ("SerialNumber", Plist::string(serial)),
                ]),
            ),
        ])
    }

    #[cfg(unix)]
    struct FakeUsbmux {
        path: PathBuf,
        requests: mpsc::Receiver<Vec<u8>>,
        handle: Option<thread::JoinHandle<()>>,
    }

    #[cfg(unix)]
    impl FakeUsbmux {
        fn start(connections: usize) -> Self {
            use std::os::unix::net::UnixListener;
            let path = std::env::temp_dir().join(format!(
                "mgo-usbmux-test-{}-{}.sock",
                std::process::id(),
                std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .unwrap()
                    .as_nanos()
            ));
            let _ = std::fs::remove_file(&path);
            let listener = UnixListener::bind(&path).expect("bind fake usbmuxd");
            let (sender, requests) = mpsc::channel();
            let handle = thread::spawn(move || {
                for incoming in listener.incoming().take(connections) {
                    let Ok(mut stream) = incoming else {
                        break;
                    };
                    let (_, _, payload) = read_frame(&mut stream).expect("request frame");
                    let _ = sender.send(payload.clone());
                    let request = plist::decode(&payload).expect("request plist");
                    match request.get("MessageType").and_then(Plist::as_str) {
                        Some("ListDevices") => {
                            let response = Plist::dict([(
                                "DeviceList",
                                Plist::Array(vec![
                                    device_entry(1, "00008110-001A2B3C4D5E", "USB"),
                                    device_entry(2, "00008120-00FFEEDDCCBB", "Network"),
                                ]),
                            )]);
                            write_frame(&mut stream, MESSAGE_PLIST, 1, &plist::encode(&response))
                                .expect("list response");
                        }
                        Some("Connect") => {
                            let response = Plist::dict([
                                ("MessageType", Plist::string("Result")),
                                ("Number", Plist::integer(0)),
                            ]);
                            write_frame(&mut stream, MESSAGE_RESULT, 1, &plist::encode(&response))
                                .expect("connect response");
                            stream.write_all(b"device-port-bytes").expect("payload");
                            stream.flush().expect("flush");
                        }
                        _ => {
                            let response = Plist::dict([
                                ("MessageType", Plist::string("Result")),
                                ("Number", Plist::integer(1)),
                            ]);
                            write_frame(&mut stream, MESSAGE_RESULT, 1, &plist::encode(&response))
                                .expect("error response");
                        }
                    }
                }
            });
            Self {
                path,
                requests,
                handle: Some(handle),
            }
        }

        fn client(&self) -> UsbmuxClient {
            UsbmuxClient::new(&self.path)
        }

        fn request(&self) -> Vec<u8> {
            self.requests
                .recv_timeout(Duration::from_secs(2))
                .expect("recorded request")
        }
    }

    #[cfg(unix)]
    impl Drop for FakeUsbmux {
        fn drop(&mut self) {
            let _ = std::fs::remove_file(&self.path);
            if let Some(handle) = self.handle.take() {
                let _ = handle.join();
            }
        }
    }

    #[test]
    fn frame_header_is_little_endian_and_length_includes_header() {
        let mut frame = Vec::new();
        write_frame(&mut frame, MESSAGE_PLIST, 9, b"abcd").unwrap();
        assert_eq!(frame.len(), HEADER_BYTES + 4);
        assert_eq!(&frame[0..4], &20u32.to_le_bytes());
        assert_eq!(&frame[4..8], &1u32.to_le_bytes());
        assert_eq!(&frame[8..12], &8u32.to_le_bytes());
        assert_eq!(&frame[12..16], &9u32.to_le_bytes());
        assert_eq!(&frame[16..], b"abcd");
        let (message, tag, payload) = read_frame(&mut frame.as_slice()).unwrap();
        assert_eq!((message, tag, payload), (8, 9, b"abcd".to_vec()));
    }

    #[test]
    fn bad_version_and_length_fail_closed() {
        let mut wrong_version = Vec::new();
        wrong_version.extend_from_slice(&20u32.to_le_bytes());
        wrong_version.extend_from_slice(&2u32.to_le_bytes());
        wrong_version.extend_from_slice(&8u32.to_le_bytes());
        wrong_version.extend_from_slice(&1u32.to_le_bytes());
        wrong_version.extend_from_slice(b"abcd");
        assert_eq!(
            read_frame(&mut wrong_version.as_slice()).err(),
            Some(IosError::VersionIncompatible)
        );

        let mut short = Vec::new();
        short.extend_from_slice(&8u32.to_le_bytes());
        short.extend_from_slice(&1u32.to_le_bytes());
        short.extend_from_slice(&8u32.to_le_bytes());
        short.extend_from_slice(&1u32.to_le_bytes());
        assert_eq!(
            read_frame(&mut short.as_slice()).err(),
            Some(IosError::InvalidData)
        );
    }

    #[test]
    fn result_numbers_map_to_honest_errors() {
        assert_eq!(map_result_code(1), IosError::Unsupported);
        assert_eq!(map_result_code(2), IosError::TransportDisconnected);
        assert_eq!(map_result_code(3), IosError::CapabilityUnavailable);
        assert_eq!(map_result_code(4), IosError::VersionIncompatible);
        assert_eq!(map_result_code(5), IosError::TransportDisconnected);
        assert_eq!(map_result_code(99), IosError::BackendFailed);
    }

    #[cfg(unix)]
    #[test]
    fn list_devices_parses_the_documented_device_list() {
        let server = FakeUsbmux::start(1);
        let devices = server
            .client()
            .list_devices(Duration::from_secs(1))
            .expect("device list");
        let request = server.request();
        let request = plist::decode(&request).expect("request plist");
        assert_eq!(
            request.get("MessageType").and_then(Plist::as_str),
            Some("ListDevices")
        );
        assert_eq!(devices.len(), 2);
        assert_eq!(devices[0].device_id, 1);
        assert_eq!(devices[0].stable_id(), "00008110-001A2B3C4D5E");
        assert_eq!(devices[0].connection_type, "USB");
        assert_eq!(devices[1].stable_id(), "00008120-00FFEEDDCCBB");
        assert_eq!(devices[1].connection_type, "Network");
        assert_eq!(devices[0].display_name(), "iPhone");
    }

    #[cfg(unix)]
    #[test]
    fn connect_returns_the_raw_device_port_stream() {
        let server = FakeUsbmux::start(2);
        let client = server.client();
        let devices = client.list_devices(Duration::from_secs(1)).unwrap();
        let first = server.request();
        assert_eq!(
            plist::decode(&first)
                .unwrap()
                .get("MessageType")
                .and_then(Plist::as_str),
            Some("ListDevices")
        );

        let mut stream = client
            .connect_port(&devices[1].stable_id(), WDA_PORT, Duration::from_secs(1))
            .expect("connected port");
        let request = server.request();
        let request = plist::decode(&request).unwrap();
        assert_eq!(
            request.get("MessageType").and_then(Plist::as_str),
            Some("Connect")
        );
        assert_eq!(request.get("DeviceID").and_then(Plist::as_i64), Some(2));
        assert_eq!(
            request.get("PortNumber").and_then(Plist::as_i64),
            Some(i64::from(WDA_PORT.to_be()))
        );
        let mut bytes = Vec::new();
        std::io::Read::read_to_end(&mut stream, &mut bytes).unwrap();
        assert_eq!(bytes, b"device-port-bytes");
    }

    #[cfg(unix)]
    #[test]
    fn a_non_zero_result_number_is_not_a_success() {
        let path = std::env::temp_dir().join(format!(
            "mgo-usbmux-error-{}-{}.sock",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let _ = std::fs::remove_file(&path);
        let listener = UnixListener::bind(&path).unwrap();
        let handle = thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            let (_, _, _) = read_frame(&mut stream).unwrap();
            let response = Plist::dict([
                ("MessageType", Plist::string("Result")),
                ("Number", Plist::integer(3)),
            ]);
            write_frame(&mut stream, MESSAGE_RESULT, 1, &plist::encode(&response)).unwrap();
        });
        let client = UsbmuxClient::new(&path);
        assert_eq!(
            client.list_devices(Duration::from_secs(1)),
            Err(IosError::CapabilityUnavailable)
        );
        let _ = handle.join();
        let _ = std::fs::remove_file(&path);
    }

    #[cfg(unix)]
    #[test]
    fn a_missing_socket_is_a_disconnected_transport() {
        let path = std::env::temp_dir().join(format!(
            "mgo-usbmux-missing-{}-{}.sock",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let _ = std::fs::remove_file(&path);
        let client = UsbmuxClient::new(path);
        assert_eq!(
            client.list_devices(Duration::from_secs(1)),
            Err(IosError::TransportDisconnected)
        );
    }

    #[cfg(unix)]
    #[test]
    fn a_silent_daemon_times_out_instead_of_hanging() {
        let path = std::env::temp_dir().join(format!(
            "mgo-usbmux-silent-{}-{}.sock",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let _ = std::fs::remove_file(&path);
        let listener = UnixListener::bind(&path).unwrap();
        let handle = thread::spawn(move || {
            let (_stream, _) = listener.accept().unwrap();
            thread::sleep(Duration::from_millis(400));
        });
        let client = UsbmuxClient::new(&path);
        let started = Instant::now();
        assert_eq!(
            client.list_devices(Duration::from_millis(100)),
            Err(IosError::Timeout)
        );
        assert!(started.elapsed() < Duration::from_secs(2));
        let _ = handle.join();
        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn zero_timeout_is_refused() {
        let client = UsbmuxClient::new("/nonexistent/usbmuxd");
        assert_eq!(
            client.list_devices(Duration::ZERO),
            Err(IosError::InvalidRequest)
        );
    }
}
