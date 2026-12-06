//! The documented lockdown handshake over a device stream.
//!
//! The handshake sends two plist requests:
//!
//! 1. `QueryType`, which identifies the service as
//!    `com.apple.mobile.lockdown`;
//! 2. `StartSession`, which asks the device to open a session for this host.
//!
//! `StartSession` is the trust decision. A device that has not trusted this
//! host answers with `PairingRequired`; a host the device no longer trusts
//! answers as revoked; only a device that returns a session id is treated as
//! `Trusted`. The adapter never assumes trust and never treats a missing
//! session id as success.
//!
//! No pairing record, private key or session token is persisted. The host id
//! and system BUID are public identifiers supplied by the caller; the session
//! id is consumed only to decide that the session is active and is never
//! returned, logged or stored.

use std::{fmt, sync::Arc, time::Duration};

use crate::{
    IosError,
    model::TrustState,
    plist::{self, MAX_PLIST_BYTES, Plist},
    transport::{Duplex, PortForward, map_io_error},
    usbmux::LOCKDOWN_PORT,
};

/// Configuration for the lockdown handshake.
pub struct LockdownConfig {
    /// The `Label` sent with each request. Documentation-only.
    pub label: String,
    /// The host identifier the device must recognise.
    pub host_id: String,
    /// The host system BUID, when one is known. It is a public identifier.
    pub system_buid: Option<String>,
    /// Whether this host has paired with the device before. This lets a
    /// `InvalidHostID` answer be reported as `TrustRevoked` rather than
    /// `PairingRequired`. It is a caller-supplied fact, not a credential.
    pub previously_paired: bool,
}

impl Default for LockdownConfig {
    fn default() -> Self {
        Self {
            label: "mgo-ios".into(),
            host_id: "mgo-ios-host".into(),
            system_buid: None,
            previously_paired: false,
        }
    }
}

impl fmt::Debug for LockdownConfig {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("LockdownConfig")
            .field("label", &self.label)
            .field("host_id", &self.host_id)
            .field("system_buid_present", &self.system_buid.is_some())
            .field("previously_paired", &self.previously_paired)
            .finish()
    }
}

/// The result of a lockdown handshake.
///
/// There is deliberately no session-id field: the token is consumed to decide
/// that the session is active and then dropped.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LockdownHandshake {
    pub trust: TrustState,
    pub product_version: Option<String>,
    pub device_name: Option<String>,
    pub session_active: bool,
}

/// One lockdown client bound to a device port.
pub struct LockdownClient {
    forward: Arc<dyn PortForward>,
    device_id: String,
    config: LockdownConfig,
}

impl LockdownClient {
    pub fn new(
        forward: Arc<dyn PortForward>,
        device_id: impl Into<String>,
        config: LockdownConfig,
    ) -> Self {
        Self {
            forward,
            device_id: device_id.into(),
            config,
        }
    }

    /// Run `QueryType` followed by `StartSession` on the lockdown port.
    pub fn start_session(&self, timeout: Duration) -> Result<LockdownHandshake, IosError> {
        if timeout.is_zero() || self.device_id.is_empty() || self.config.host_id.is_empty() {
            return Err(IosError::InvalidRequest);
        }
        // Both requests run on the one connected socket, as the documented
        // handshake does. The protocol is strictly request/response, so the
        // second response cannot already be buffered when the first is read.
        let mut stream = self.open(timeout)?;
        let service = self.query_type(stream.as_mut())?;
        if service != "com.apple.mobile.lockdown" {
            // The port answered, but it is not the documented service. Do not
            // guess at another protocol.
            return Err(IosError::CapabilityUnavailable);
        }
        let response = self.start_session_request(stream.as_mut())?;
        Ok(map_start_session(&response, self.config.previously_paired))
    }

    fn query_type(&self, stream: &mut dyn Duplex) -> Result<String, IosError> {
        let request = Plist::dict([
            ("Label", Plist::string(self.config.label.clone())),
            ("Request", Plist::string("QueryType")),
        ]);
        write_plist(stream, &request)?;
        let response = read_plist(stream)?;
        response
            .get("Type")
            .and_then(Plist::as_str)
            .map(str::to_string)
            .ok_or(IosError::InvalidData)
    }

    fn start_session_request(&self, stream: &mut dyn Duplex) -> Result<Plist, IosError> {
        let mut entries = vec![
            ("HostID", Plist::string(self.config.host_id.clone())),
            ("Label", Plist::string(self.config.label.clone())),
            ("Request", Plist::string("StartSession")),
        ];
        if let Some(system_buid) = &self.config.system_buid {
            entries.push(("SystemBUID", Plist::string(system_buid.clone())));
        }
        let request = Plist::dict(entries);
        write_plist(stream, &request)?;
        read_plist(stream)
    }

    fn open(&self, timeout: Duration) -> Result<Box<dyn Duplex>, IosError> {
        let mut stream = self.forward.open(&self.device_id, LOCKDOWN_PORT, timeout)?;
        stream.set_timeouts(timeout)?;
        Ok(stream)
    }
}

fn map_start_session(response: &Plist, previously_paired: bool) -> LockdownHandshake {
    if let Some(error) = response.get("Error").and_then(Plist::as_str) {
        let trust = match error {
            // The device does not recognise this host.
            "InvalidHostID" | "InvalidHostIDWithHostID" => {
                if previously_paired {
                    TrustState::Revoked
                } else {
                    TrustState::PairingRequired
                }
            }
            // The device is waiting for a human to accept the pairing prompt.
            "PairingDialogResponsePending" | "PairingRequired" => TrustState::PairingRequired,
            // The human declined, or trust was withdrawn.
            "PairingDialogResponseDenied" | "UserDeniedPairing" | "TrustRevoked" => {
                TrustState::Revoked
            }
            _ => {
                return LockdownHandshake {
                    trust: TrustState::Unknown,
                    product_version: None,
                    device_name: None,
                    session_active: false,
                };
            }
        };
        return LockdownHandshake {
            trust,
            product_version: None,
            device_name: None,
            session_active: false,
        };
    }

    let session_active = response.get("SessionID").is_some()
        || response
            .get("EnableSessionID")
            .and_then(Plist::as_bool)
            .unwrap_or(false);
    LockdownHandshake {
        trust: if session_active {
            TrustState::Trusted
        } else {
            TrustState::Unknown
        },
        product_version: response
            .get("ProductVersion")
            .and_then(Plist::as_str)
            .map(str::to_string),
        device_name: response
            .get("DeviceName")
            .and_then(Plist::as_str)
            .map(str::to_string),
        session_active,
    }
}

fn write_plist(stream: &mut dyn Duplex, value: &Plist) -> Result<(), IosError> {
    let document = plist::encode(value);
    stream.write_all(&document).map_err(map_io_error)?;
    stream.flush().map_err(map_io_error)
}

fn read_plist(stream: &mut dyn Duplex) -> Result<Plist, IosError> {
    let mut buffer = Vec::new();
    let mut chunk = [0u8; 4096];
    loop {
        if let Some(end) = find_document_end(&buffer) {
            return plist::decode(&buffer[..end]);
        }
        if buffer.len() > MAX_PLIST_BYTES {
            return Err(IosError::InvalidData);
        }
        let read = stream.read(&mut chunk).map_err(map_io_error)?;
        if read == 0 {
            // A complete document cannot arrive after EOF. An incomplete one is
            // a disconnected transport, never an empty success.
            return Err(IosError::TransportDisconnected);
        }
        buffer.extend_from_slice(&chunk[..read]);
    }
}

fn find_document_end(buffer: &[u8]) -> Option<usize> {
    const CLOSING: &[u8] = b"</plist>";
    buffer
        .windows(CLOSING.len())
        .position(|window| window == CLOSING)
        .map(|index| index + CLOSING.len())
}

#[cfg(test)]
mod tests {
    use std::{
        io::{Read, Write},
        net::{TcpListener, TcpStream},
        sync::{
            Arc,
            mpsc::{self, Receiver},
        },
        thread,
        time::Duration,
    };

    use super::*;
    use crate::transport::LoopbackPortForward;

    const TIMEOUT: Duration = Duration::from_secs(1);

    struct FakeLockdown {
        forward: Arc<LoopbackPortForward>,
        requests: Receiver<Vec<u8>>,
        handle: Option<thread::JoinHandle<()>>,
    }

    impl FakeLockdown {
        fn start(responses: Vec<Plist>) -> Self {
            let listener = TcpListener::bind("127.0.0.1:0").unwrap();
            let address = listener.local_addr().unwrap();
            let (sender, requests) = mpsc::channel();
            let handle = thread::spawn(move || {
                let Ok((mut stream, _)) = listener.accept() else {
                    return;
                };
                for response in responses {
                    let request = read_plist_from_socket(&mut stream);
                    let _ = sender.send(plist::encode(&request));
                    let document = plist::encode(&response);
                    let _ = stream.write_all(&document);
                    let _ = stream.flush();
                }
            });
            Self {
                forward: Arc::new(LoopbackPortForward::new(address)),
                requests,
                handle: Some(handle),
            }
        }

        fn client(&self, config: LockdownConfig) -> LockdownClient {
            LockdownClient::new(self.forward.clone(), "device-1", config)
        }

        fn request(&self) -> Plist {
            let bytes = self
                .requests
                .recv_timeout(Duration::from_secs(2))
                .expect("recorded lockdown request");
            plist::decode(&bytes).expect("request plist")
        }
    }

    impl Drop for FakeLockdown {
        fn drop(&mut self) {
            if let Some(handle) = self.handle.take() {
                let _ = handle.join();
            }
        }
    }

    fn read_plist_from_socket(stream: &mut TcpStream) -> Plist {
        let mut buffer = Vec::new();
        let mut chunk = [0u8; 1024];
        loop {
            if let Some(end) = find_document_end(&buffer) {
                return plist::decode(&buffer[..end]).expect("request document");
            }
            let read = stream.read(&mut chunk).expect("read request");
            if read == 0 {
                panic!("fake lockdown saw an incomplete request");
            }
            buffer.extend_from_slice(&chunk[..read]);
        }
    }

    fn query_response() -> Plist {
        Plist::dict([("Type", Plist::string("com.apple.mobile.lockdown"))])
    }

    fn session_response(entries: impl IntoIterator<Item = (&'static str, Plist)>) -> Plist {
        Plist::dict(entries)
    }

    #[test]
    fn trusted_device_returns_an_active_session() {
        let server = FakeLockdown::start(vec![
            query_response(),
            session_response([
                ("EnableSessionID", Plist::Bool(true)),
                ("SessionID", Plist::string("opaque-session-token")),
                ("ProductVersion", Plist::string("18.7.8")),
                ("DeviceName", Plist::string("iPhone")),
            ]),
        ]);
        let handshake = server
            .client(LockdownConfig::default())
            .start_session(TIMEOUT)
            .expect("trusted handshake");
        assert_eq!(handshake.trust, TrustState::Trusted);
        assert!(handshake.session_active);
        assert_eq!(handshake.product_version.as_deref(), Some("18.7.8"));
        assert_eq!(handshake.device_name.as_deref(), Some("iPhone"));
        // The session token is not part of the returned value.
        assert!(!format!("{handshake:?}").contains("opaque-session-token"));

        let query = server.request();
        assert_eq!(
            query.get("Request").and_then(Plist::as_str),
            Some("QueryType")
        );
        let start = server.request();
        assert_eq!(
            start.get("Request").and_then(Plist::as_str),
            Some("StartSession")
        );
        assert_eq!(
            start.get("HostID").and_then(Plist::as_str),
            Some("mgo-ios-host")
        );
        assert!(start.get("SystemBUID").is_none());
    }

    #[test]
    fn untrusted_device_maps_to_pairing_required() {
        let server = FakeLockdown::start(vec![
            query_response(),
            session_response([("Error", Plist::string("InvalidHostID"))]),
        ]);
        let handshake = server
            .client(LockdownConfig::default())
            .start_session(TIMEOUT)
            .unwrap();
        assert_eq!(handshake.trust, TrustState::PairingRequired);
        assert!(!handshake.session_active);
    }

    #[test]
    fn previously_paired_invalid_host_maps_to_trust_revoked() {
        let server = FakeLockdown::start(vec![
            query_response(),
            session_response([("Error", Plist::string("InvalidHostID"))]),
        ]);
        let handshake = server
            .client(LockdownConfig {
                previously_paired: true,
                ..LockdownConfig::default()
            })
            .start_session(TIMEOUT)
            .unwrap();
        assert_eq!(handshake.trust, TrustState::Revoked);
    }

    #[test]
    fn pending_pairing_dialog_maps_to_pairing_required() {
        let server = FakeLockdown::start(vec![
            query_response(),
            session_response([("Error", Plist::string("PairingDialogResponsePending"))]),
        ]);
        let handshake = server
            .client(LockdownConfig::default())
            .start_session(TIMEOUT)
            .unwrap();
        assert_eq!(handshake.trust, TrustState::PairingRequired);
    }

    #[test]
    fn denied_pairing_dialog_maps_to_trust_revoked() {
        let server = FakeLockdown::start(vec![
            query_response(),
            session_response([("Error", Plist::string("PairingDialogResponseDenied"))]),
        ]);
        let handshake = server
            .client(LockdownConfig::default())
            .start_session(TIMEOUT)
            .unwrap();
        assert_eq!(handshake.trust, TrustState::Revoked);
    }

    #[test]
    fn an_unknown_error_is_never_reported_as_trusted() {
        let server = FakeLockdown::start(vec![
            query_response(),
            session_response([("Error", Plist::string("SomethingElse"))]),
        ]);
        let handshake = server
            .client(LockdownConfig::default())
            .start_session(TIMEOUT)
            .unwrap();
        assert_eq!(handshake.trust, TrustState::Unknown);
        assert!(!handshake.session_active);
    }

    #[test]
    fn a_missing_session_id_is_not_success() {
        let server = FakeLockdown::start(vec![query_response(), session_response([])]);
        let handshake = server
            .client(LockdownConfig::default())
            .start_session(TIMEOUT)
            .unwrap();
        assert_eq!(handshake.trust, TrustState::Unknown);
        assert!(!handshake.session_active);
    }

    #[test]
    fn the_wrong_service_fails_closed() {
        let server = FakeLockdown::start(vec![Plist::dict([(
            "Type",
            Plist::string("com.apple.something.else"),
        )])]);
        assert_eq!(
            server
                .client(LockdownConfig::default())
                .start_session(TIMEOUT),
            Err(IosError::CapabilityUnavailable)
        );
    }

    #[test]
    fn a_disconnected_stream_fails_closed() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let address = listener.local_addr().unwrap();
        let handle = thread::spawn(move || {
            if let Ok((stream, _)) = listener.accept() {
                drop(stream);
            }
        });
        let client = LockdownClient::new(
            Arc::new(LoopbackPortForward::new(address)),
            "device-1",
            LockdownConfig::default(),
        );
        assert_eq!(
            client.start_session(TIMEOUT),
            Err(IosError::TransportDisconnected)
        );
        let _ = handle.join();
    }

    #[test]
    fn config_debug_does_not_render_the_buid() {
        let config = LockdownConfig {
            system_buid: Some("public-buid-value".into()),
            ..LockdownConfig::default()
        };
        let rendered = format!("{config:?}");
        assert!(!rendered.contains("public-buid-value"));
        assert!(rendered.contains("system_buid_present: true"));
    }
}
