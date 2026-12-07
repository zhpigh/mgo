//! Android on-device execution behind [`NativeBridge`].
//!
//! The embedded host app runs an Android `AccessibilityService`. Android's
//! documented accessibility surface is the only public way for a non-privileged
//! app to observe and drive *other* apps on the device:
//!
//! * `AccessibilityService.getWindows()` enumerates windows and their nodes.
//! * `AccessibilityNodeInfo.performAction(...)` performs `ACTION_CLICK` and
//!   `ACTION_SET_TEXT` on a node.
//! * `AccessibilityService.dispatchGesture(...)` injects a touch/swipe path.
//! * `AccessibilityService.performGlobalAction(...)` performs BACK/HOME/etc.
//!
//! Rust cannot call those Java methods without a JVM, so this bridge is the
//! Rust half of a two-part on-device path. It is a genuine local-IPC client:
//! it connects to the host app's accessibility service over a filesystem
//! `AF_UNIX` socket (Android `LocalServerSocket`, documented), verifies the
//! server's uid against its own, writes a closed typed request, and maps the
//! service's explicit effect classification onto [`NativeExecution`]. The
//! service half performs the documented Android calls and reports what actually
//! happened. Nothing here simulates an effect: a transport that cannot read the
//! service's terminal reply reports uncertainty instead of success or a clean
//! failure.
//!
//! See `docs/reports/phase1-mobile-native-and-sdk-2026-12-06.md` for the exact
//! platform citations, the capability matrix, and what remains device-unverified.

use std::{
    io::{BufRead, BufReader, Write},
    path::PathBuf,
    time::Duration,
};

use serde::{Deserialize, Serialize};

use crate::{
    model::LocalTarget,
    native::{NativeBridge, NativeExecution},
    peer_cred,
};

/// Version of the bridge/service wire contract. It is independent of the WP1
/// protocol version and the phone API version.
pub const BRIDGE_PROTOCOL_VERSION: u32 = 1;
/// Upper bound on one request line.
pub const MAX_REQUEST_BYTES: usize = 64 * 1024;
/// Upper bound on one reply line.
pub const MAX_REPLY_BYTES: usize = 1024 * 1024;
/// Default per-call connect/read/write deadline.
pub const DEFAULT_IO_TIMEOUT: Duration = Duration::from_secs(10);

/// A closed, typed action the accessibility service can perform.
///
/// `node_id` is an opaque, service-issued node handle. `text` is carried only in
/// this request and is never logged, retained, or echoed in an error.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum AndroidAction {
    TapNode {
        node_id: String,
    },
    TapPoint {
        x: i32,
        y: i32,
    },
    SetText {
        node_id: String,
        text: String,
    },
    GlobalAction {
        action: GlobalActionName,
    },
    Swipe {
        from_x: i32,
        from_y: i32,
        to_x: i32,
        to_y: i32,
        duration_ms: u32,
    },
}

/// The global actions Android documents for `performGlobalAction`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum GlobalActionName {
    Back,
    Home,
    Recents,
    Notifications,
}

/// One request line written to the accessibility service.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "op", rename_all = "snake_case", deny_unknown_fields)]
pub enum BridgeRequest {
    Discover {
        protocol: u32,
    },
    Execute {
        protocol: u32,
        operation_id: String,
        action: AndroidAction,
    },
    Cancel {
        protocol: u32,
        operation_id: String,
    },
    ReleaseHeldInput {
        protocol: u32,
    },
}

/// One service-advertised target. The service issues opaque ids; it must not
/// expose raw package names or raw window identifiers here.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ServiceTarget {
    pub target_id: String,
    pub surface_id: String,
    pub discovery_revision: u64,
}

/// One reply line read from the accessibility service.
///
/// The effect classification is explicit. `Refused` means the service did not
/// begin the action (provable no effect); `Error` means the service failed after
/// it may have begun (never downgraded to a clean failure).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "status", rename_all = "snake_case", deny_unknown_fields)]
pub enum ServiceReply {
    Discovered {
        protocol: u32,
        targets: Vec<ServiceTarget>,
    },
    Completed {
        protocol: u32,
        operation_id: String,
    },
    FailedNoEffect {
        protocol: u32,
        operation_id: String,
    },
    PartialEffect {
        protocol: u32,
        operation_id: String,
    },
    OutcomeUnknown {
        protocol: u32,
        operation_id: String,
    },
    Pending {
        protocol: u32,
        operation_id: String,
    },
    Cancelled {
        protocol: u32,
        operation_id: String,
    },
    CancelUnsupported {
        protocol: u32,
        operation_id: String,
    },
    Released {
        protocol: u32,
        held_input_present: bool,
    },
    ReleaseUnsupported {
        protocol: u32,
    },
    Refused {
        protocol: u32,
        code: String,
    },
    Error {
        protocol: u32,
        code: String,
    },
}

impl ServiceReply {
    fn protocol(&self) -> u32 {
        match self {
            Self::Discovered { protocol, .. }
            | Self::Completed { protocol, .. }
            | Self::FailedNoEffect { protocol, .. }
            | Self::PartialEffect { protocol, .. }
            | Self::OutcomeUnknown { protocol, .. }
            | Self::Pending { protocol, .. }
            | Self::Cancelled { protocol, .. }
            | Self::CancelUnsupported { protocol, .. }
            | Self::Released { protocol, .. }
            | Self::ReleaseUnsupported { protocol }
            | Self::Refused { protocol, .. }
            | Self::Error { protocol, .. } => *protocol,
        }
    }

    fn operation_id(&self) -> Option<&str> {
        match self {
            Self::Completed { operation_id, .. }
            | Self::FailedNoEffect { operation_id, .. }
            | Self::PartialEffect { operation_id, .. }
            | Self::OutcomeUnknown { operation_id, .. }
            | Self::Pending { operation_id, .. }
            | Self::Cancelled { operation_id, .. }
            | Self::CancelUnsupported { operation_id, .. } => Some(operation_id),
            _ => None,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum TransportFailure {
    /// Nothing was written to the service, so no effect is possible.
    NotSent,
    /// The request may have reached the service; the effect is unresolved.
    Unknown,
}

/// A real [`NativeBridge`] over the Android accessibility service.
#[derive(Debug, Clone)]
pub struct AndroidAccessibilityBridge {
    socket_path: PathBuf,
    own_uid: u32,
    io_timeout: Duration,
}

impl AndroidAccessibilityBridge {
    /// Build a bridge for the host app's accessibility-service socket.
    ///
    /// Fails when the process uid cannot be read; without it the bridge cannot
    /// verify that it is talking to a service in its own sandbox.
    pub fn connect(socket_path: impl Into<PathBuf>) -> std::io::Result<Self> {
        Ok(Self {
            socket_path: socket_path.into(),
            own_uid: peer_cred::current_uid()?,
            io_timeout: DEFAULT_IO_TIMEOUT,
        })
    }

    /// Override the connect/read/write deadline for a slow service.
    pub fn with_timeout(mut self, timeout: Duration) -> Self {
        self.io_timeout = timeout;
        self
    }

    pub fn socket_path(&self) -> &std::path::Path {
        &self.socket_path
    }

    fn round_trip(&self, request: &BridgeRequest) -> Result<ServiceReply, TransportFailure> {
        let mut line = serde_json::to_vec(request).map_err(|_| TransportFailure::NotSent)?;
        if line.len() > MAX_REQUEST_BYTES {
            return Err(TransportFailure::NotSent);
        }
        line.push(b'\n');

        let mut stream = std::os::unix::net::UnixStream::connect(&self.socket_path)
            .map_err(|_| TransportFailure::NotSent)?;
        // Only talk to a service that runs in this app's own sandbox. A socket
        // planted by another uid is refused before any bytes are written.
        let peer = peer_cred::peer_uid(&stream).map_err(|_| TransportFailure::NotSent)?;
        if peer != self.own_uid {
            return Err(TransportFailure::NotSent);
        }
        let _ = stream.set_read_timeout(Some(self.io_timeout));
        let _ = stream.set_write_timeout(Some(self.io_timeout));

        if stream.write_all(&line).is_err() || stream.flush().is_err() {
            return Err(TransportFailure::Unknown);
        }

        let mut reader = BufReader::new(stream);
        let reply = read_limited_line(&mut reader, MAX_REPLY_BYTES)
            .map_err(|_| TransportFailure::Unknown)?
            .ok_or(TransportFailure::Unknown)?;
        serde_json::from_slice(&reply).map_err(|_| TransportFailure::Unknown)
    }
}

impl NativeBridge for AndroidAccessibilityBridge {
    fn discover_targets(&self) -> Vec<LocalTarget> {
        match self.round_trip(&BridgeRequest::Discover {
            protocol: BRIDGE_PROTOCOL_VERSION,
        }) {
            Ok(ServiceReply::Discovered { protocol, targets })
                if protocol == BRIDGE_PROTOCOL_VERSION =>
            {
                targets
                    .into_iter()
                    .filter(|target| !target.target_id.is_empty() && !target.surface_id.is_empty())
                    .map(|target| LocalTarget {
                        target_id: target.target_id,
                        surface_id: target.surface_id,
                        discovery_revision: target.discovery_revision,
                    })
                    .collect()
            }
            // An unreachable or malformed service advertises no targets. The
            // runtime then has nothing to open a session against.
            _ => Vec::new(),
        }
    }

    fn execute(&self, operation_id: &str, payload: &str) -> Result<NativeExecution, String> {
        let action: AndroidAction = match serde_json::from_str(payload) {
            Ok(action) => action,
            // The action was refused before any bytes left this process.
            Err(_) => return Ok(NativeExecution::FailedNoEffect),
        };
        let request = BridgeRequest::Execute {
            protocol: BRIDGE_PROTOCOL_VERSION,
            operation_id: operation_id.to_owned(),
            action,
        };
        match self.round_trip(&request) {
            Err(TransportFailure::NotSent) => Ok(NativeExecution::FailedNoEffect),
            Err(TransportFailure::Unknown) => Err("native_transport_unknown".into()),
            Ok(reply) => {
                if reply.protocol() != BRIDGE_PROTOCOL_VERSION {
                    return Err("native_reply_mismatch".into());
                }
                match reply {
                    // A refusal is the one failure the service can prove had no
                    // effect; it carries no operation identity.
                    ServiceReply::Refused { .. } => Ok(NativeExecution::FailedNoEffect),
                    // A service-side error may have happened after the action
                    // began. Never downgrade it to a clean failure.
                    ServiceReply::Error { .. } => Ok(NativeExecution::OutcomeUnknown),
                    reply => {
                        if reply.operation_id() != Some(operation_id) {
                            return Err("native_reply_mismatch".into());
                        }
                        match reply {
                            ServiceReply::Completed { .. } => Ok(NativeExecution::Completed),
                            ServiceReply::FailedNoEffect { .. } => {
                                Ok(NativeExecution::FailedNoEffect)
                            }
                            ServiceReply::PartialEffect { .. } => {
                                Ok(NativeExecution::PartialEffect)
                            }
                            ServiceReply::OutcomeUnknown { .. } => {
                                Ok(NativeExecution::OutcomeUnknown)
                            }
                            ServiceReply::Pending { .. } => Ok(NativeExecution::Pending),
                            _ => Err("native_reply_mismatch".into()),
                        }
                    }
                }
            }
        }
    }

    fn cancel(&self, operation_id: &str) -> Result<(), String> {
        let request = BridgeRequest::Cancel {
            protocol: BRIDGE_PROTOCOL_VERSION,
            operation_id: operation_id.to_owned(),
        };
        match self.round_trip(&request) {
            Ok(ServiceReply::Cancelled {
                protocol,
                operation_id: replied,
            }) if protocol == BRIDGE_PROTOCOL_VERSION && replied == operation_id => Ok(()),
            // Android's accessibility API has no documented cancellation
            // primitive for an already-dispatched gesture. Say so instead of
            // reporting a cancellation that did not happen.
            Ok(ServiceReply::CancelUnsupported { .. }) => Err("cancellation_unsupported".into()),
            Ok(_) => Err("native_reply_mismatch".into()),
            Err(_) => Err("native_transport_unknown".into()),
        }
    }

    fn release_held_input(&self) -> Result<(), String> {
        let request = BridgeRequest::ReleaseHeldInput {
            protocol: BRIDGE_PROTOCOL_VERSION,
        };
        match self.round_trip(&request) {
            // `held_input_present` records whether the service had to lift
            // something. A successful reply always means the service verified
            // that no held input remains.
            Ok(ServiceReply::Released { protocol, .. }) if protocol == BRIDGE_PROTOCOL_VERSION => {
                Ok(())
            }
            Ok(ServiceReply::ReleaseUnsupported { .. }) => {
                Err("held_input_release_unsupported".into())
            }
            Ok(_) => Err("native_reply_mismatch".into()),
            Err(_) => Err("native_transport_unknown".into()),
        }
    }
}

fn read_limited_line<R: BufRead>(reader: &mut R, max: usize) -> std::io::Result<Option<Vec<u8>>> {
    let mut line = Vec::with_capacity(max.min(8 * 1024));
    loop {
        let available = reader.fill_buf()?;
        if available.is_empty() {
            return if line.is_empty() {
                Ok(None)
            } else {
                Err(std::io::Error::new(
                    std::io::ErrorKind::UnexpectedEof,
                    "incomplete reply",
                ))
            };
        }
        let newline = available.iter().position(|byte| *byte == b'\n');
        let needed = newline.map_or(available.len(), |index| index + 1);
        if line.len() + needed > max {
            return Err(std::io::Error::new(
                std::io::ErrorKind::InvalidData,
                "reply too large",
            ));
        }
        line.extend_from_slice(&available[..needed]);
        reader.consume(needed);
        if newline.is_some() {
            return Ok(Some(line));
        }
    }
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use std::{
        io::BufReader,
        os::unix::net::UnixListener,
        path::PathBuf,
        sync::{
            Arc, Mutex,
            atomic::{AtomicBool, AtomicU64, Ordering},
        },
        thread::{self, JoinHandle},
    };

    struct TestService {
        path: PathBuf,
        observed: Arc<Mutex<Vec<BridgeRequest>>>,
        stop: Arc<AtomicBool>,
        handle: Option<JoinHandle<()>>,
    }

    impl TestService {
        fn start(responder: impl Fn(&BridgeRequest) -> ServiceReply + Send + 'static) -> Self {
            static COUNTER: AtomicU64 = AtomicU64::new(0);
            let sequence = COUNTER.fetch_add(1, Ordering::Relaxed);
            let path = std::env::temp_dir().join(format!(
                "mgo-android-bridge-{}-{}-{sequence}.sock",
                std::process::id(),
                std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .map(|value| value.as_nanos())
                    .unwrap_or_default()
            ));
            let _ = std::fs::remove_file(&path);
            let listener = UnixListener::bind(&path).expect("bind test service socket");
            listener
                .set_nonblocking(true)
                .expect("nonblocking listener");
            let observed = Arc::new(Mutex::new(Vec::new()));
            let stop = Arc::new(AtomicBool::new(false));
            let thread_observed = Arc::clone(&observed);
            let thread_stop = Arc::clone(&stop);
            let handle = thread::spawn(move || {
                while !thread_stop.load(Ordering::Relaxed) {
                    match listener.accept() {
                        Ok((mut stream, _)) => {
                            // Darwin can inherit the listener's nonblocking mode on accept.
                            stream.set_nonblocking(false).expect("blocking test stream");
                            stream
                                .set_read_timeout(Some(Duration::from_secs(2)))
                                .expect("set test stream read timeout");
                            let clone = match stream.try_clone() {
                                Ok(clone) => clone,
                                Err(_) => continue,
                            };
                            let mut reader = BufReader::new(clone);
                            let mut line = Vec::new();
                            if reader.read_until(b'\n', &mut line).is_err() || line.is_empty() {
                                continue;
                            }
                            let Ok(request) = serde_json::from_slice::<BridgeRequest>(&line) else {
                                continue;
                            };
                            let reply = responder(&request);
                            thread_observed
                                .lock()
                                .expect("observed mutex")
                                .push(request);
                            if let Ok(mut bytes) = serde_json::to_vec(&reply) {
                                bytes.push(b'\n');
                                let _ = stream.write_all(&bytes);
                                let _ = stream.flush();
                            }
                        }
                        Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {
                            thread::sleep(Duration::from_millis(2));
                        }
                        Err(_) => break,
                    }
                }
            });
            Self {
                path,
                observed,
                stop,
                handle: Some(handle),
            }
        }

        fn bridge(&self) -> AndroidAccessibilityBridge {
            AndroidAccessibilityBridge::connect(&self.path).expect("connect bridge")
        }

        fn observed(&self) -> Vec<BridgeRequest> {
            self.observed.lock().expect("observed mutex").clone()
        }
    }

    impl Drop for TestService {
        fn drop(&mut self) {
            self.stop.store(true, Ordering::Relaxed);
            if let Some(handle) = self.handle.take() {
                let _ = handle.join();
            }
            let _ = std::fs::remove_file(&self.path);
        }
    }

    fn target() -> LocalTarget {
        LocalTarget {
            target_id: "surface-1".into(),
            surface_id: "main".into(),
            discovery_revision: 1,
        }
    }

    fn action_payload() -> String {
        serde_json::to_string(&AndroidAction::TapNode {
            node_id: "node-7".into(),
        })
        .expect("serialize action")
    }

    fn execute_reply(status: &str, operation_id: &str) -> ServiceReply {
        match status {
            "completed" => ServiceReply::Completed {
                protocol: BRIDGE_PROTOCOL_VERSION,
                operation_id: operation_id.into(),
            },
            "failed_no_effect" => ServiceReply::FailedNoEffect {
                protocol: BRIDGE_PROTOCOL_VERSION,
                operation_id: operation_id.into(),
            },
            "partial_effect" => ServiceReply::PartialEffect {
                protocol: BRIDGE_PROTOCOL_VERSION,
                operation_id: operation_id.into(),
            },
            "outcome_unknown" => ServiceReply::OutcomeUnknown {
                protocol: BRIDGE_PROTOCOL_VERSION,
                operation_id: operation_id.into(),
            },
            "pending" => ServiceReply::Pending {
                protocol: BRIDGE_PROTOCOL_VERSION,
                operation_id: operation_id.into(),
            },
            other => panic!("unknown test status {other}"),
        }
    }

    #[test]
    fn discovery_maps_service_targets_and_drops_unusable_rows() {
        let service = TestService::start(|_| ServiceReply::Discovered {
            protocol: BRIDGE_PROTOCOL_VERSION,
            targets: vec![
                ServiceTarget {
                    target_id: "surface-1".into(),
                    surface_id: "main".into(),
                    discovery_revision: 1,
                },
                ServiceTarget {
                    target_id: String::new(),
                    surface_id: "main".into(),
                    discovery_revision: 1,
                },
            ],
        });
        let bridge = service.bridge();
        assert_eq!(bridge.discover_targets(), vec![target()]);
    }

    #[test]
    fn unreachable_service_advertises_no_targets() {
        let path = std::env::temp_dir().join(format!(
            "mgo-android-missing-{}-{}.sock",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|value| value.as_nanos())
                .unwrap_or_default()
        ));
        let bridge = AndroidAccessibilityBridge::connect(path).expect("connect");
        assert!(bridge.discover_targets().is_empty());
        assert_eq!(
            bridge.execute("op-1", &action_payload()),
            Ok(NativeExecution::FailedNoEffect)
        );
        assert!(bridge.cancel("op-1").is_err());
        assert!(bridge.release_held_input().is_err());
    }

    #[test]
    fn execute_forwards_the_typed_payload_and_maps_every_effect_class() {
        for (status, expected) in [
            ("completed", NativeExecution::Completed),
            ("failed_no_effect", NativeExecution::FailedNoEffect),
            ("partial_effect", NativeExecution::PartialEffect),
            ("outcome_unknown", NativeExecution::OutcomeUnknown),
            ("pending", NativeExecution::Pending),
        ] {
            let service = TestService::start(move |request| match request {
                BridgeRequest::Execute { operation_id, .. } => execute_reply(status, operation_id),
                _ => ServiceReply::Refused {
                    protocol: BRIDGE_PROTOCOL_VERSION,
                    code: "unexpected".into(),
                },
            });
            let bridge = service.bridge();
            assert_eq!(
                bridge.execute("op-1", &action_payload()),
                Ok(expected),
                "status {status}"
            );
            let observed = service.observed();
            let BridgeRequest::Execute {
                operation_id,
                action,
                ..
            } = &observed[0]
            else {
                panic!("expected an execute request");
            };
            assert_eq!(operation_id.as_str(), "op-1");
            assert_eq!(
                action,
                &AndroidAction::TapNode {
                    node_id: "node-7".into()
                }
            );
        }
    }

    #[test]
    fn malformed_payload_is_refused_before_any_transport_use() {
        let service = TestService::start(|_| ServiceReply::Completed {
            protocol: BRIDGE_PROTOCOL_VERSION,
            operation_id: "op-1".into(),
        });
        let bridge = service.bridge();
        assert_eq!(
            bridge.execute("op-1", "not-an-action"),
            Ok(NativeExecution::FailedNoEffect)
        );
        assert!(service.observed().is_empty());
    }

    #[test]
    fn a_reply_that_names_another_operation_is_uncertain_not_success() {
        let service = TestService::start(|_| ServiceReply::Completed {
            protocol: BRIDGE_PROTOCOL_VERSION,
            operation_id: "op-other".into(),
        });
        let bridge = service.bridge();
        assert!(bridge.execute("op-1", &action_payload()).is_err());
    }

    #[test]
    fn service_error_after_dispatch_is_uncertain() {
        let service = TestService::start(|_| ServiceReply::Error {
            protocol: BRIDGE_PROTOCOL_VERSION,
            code: "service_failed".into(),
        });
        let bridge = service.bridge();
        assert_eq!(
            bridge.execute("op-1", &action_payload()),
            Ok(NativeExecution::OutcomeUnknown)
        );
    }

    #[test]
    fn cancel_and_release_report_platform_limits_honestly() {
        let service = TestService::start(|request| match request {
            BridgeRequest::Cancel { operation_id, .. } => ServiceReply::CancelUnsupported {
                protocol: BRIDGE_PROTOCOL_VERSION,
                operation_id: operation_id.clone(),
            },
            BridgeRequest::ReleaseHeldInput { .. } => ServiceReply::ReleaseUnsupported {
                protocol: BRIDGE_PROTOCOL_VERSION,
            },
            _ => ServiceReply::Error {
                protocol: BRIDGE_PROTOCOL_VERSION,
                code: "unexpected".into(),
            },
        });
        let bridge = service.bridge();
        assert_eq!(
            bridge.cancel("op-1"),
            Err("cancellation_unsupported".into())
        );
        assert_eq!(
            bridge.release_held_input(),
            Err("held_input_release_unsupported".into())
        );
    }

    #[test]
    fn cancel_and_release_succeed_only_when_the_service_confirms() {
        let service = TestService::start(|request| match request {
            BridgeRequest::Cancel { operation_id, .. } => ServiceReply::Cancelled {
                protocol: BRIDGE_PROTOCOL_VERSION,
                operation_id: operation_id.clone(),
            },
            BridgeRequest::ReleaseHeldInput { .. } => ServiceReply::Released {
                protocol: BRIDGE_PROTOCOL_VERSION,
                held_input_present: false,
            },
            _ => ServiceReply::Error {
                protocol: BRIDGE_PROTOCOL_VERSION,
                code: "unexpected".into(),
            },
        });
        let bridge = service.bridge();
        assert_eq!(bridge.cancel("op-1"), Ok(()));
        assert_eq!(bridge.release_held_input(), Ok(()));
    }

    #[test]
    fn a_foreign_uid_service_is_refused_before_dispatch() {
        let service = TestService::start(|_| ServiceReply::Completed {
            protocol: BRIDGE_PROTOCOL_VERSION,
            operation_id: "op-1".into(),
        });
        let mut bridge = service.bridge();
        // Pretend this process has a different uid from the service.
        bridge.own_uid = bridge.own_uid.wrapping_add(1);
        assert_eq!(
            bridge.execute("op-1", &action_payload()),
            Ok(NativeExecution::FailedNoEffect)
        );
        assert!(service.observed().is_empty());
    }

    use crate::{
        EmbeddedRuntime,
        authority::AuthorityError,
        host_app::{
            AppPeerEvidence, BrokeredLocalIpcAuthenticator, HostAppContract, HumanPresence,
            LocalIpcAuthenticator, OsEvidenceBroker, PeerCredentialBroker,
        },
        model::{ActorClass, HostAppIdentity, LocalActor},
    };
    use mgo_core::phase1::{
        identity::OperationId,
        result::{OperationState, WasDispatched},
        version::ProtocolVersion,
    };

    #[derive(Clone)]
    struct StaticBroker {
        evidence: AppPeerEvidence,
        human: HumanPresence,
    }

    impl OsEvidenceBroker for StaticBroker {
        fn app_peer(
            &self,
            _app_id: &str,
            _installation_id: &str,
        ) -> Result<AppPeerEvidence, String> {
            Ok(self.evidence.clone())
        }

        fn human_presence(&self) -> HumanPresence {
            self.human
        }
    }

    fn discovery_reply() -> ServiceReply {
        ServiceReply::Discovered {
            protocol: BRIDGE_PROTOCOL_VERSION,
            targets: vec![ServiceTarget {
                target_id: "surface-1".into(),
                surface_id: "main".into(),
                discovery_revision: 1,
            }],
        }
    }

    fn operation(seed: &str) -> OperationId {
        OperationId::new(seed).expect("valid operation id")
    }

    #[test]
    fn real_bridge_reaches_the_device_seam_with_the_expected_payload() {
        let service = TestService::start(|request| match request {
            BridgeRequest::Discover { .. } => discovery_reply(),
            BridgeRequest::Execute { operation_id, .. } => ServiceReply::Completed {
                protocol: BRIDGE_PROTOCOL_VERSION,
                operation_id: operation_id.clone(),
            },
            _ => ServiceReply::Error {
                protocol: BRIDGE_PROTOCOL_VERSION,
                code: "unexpected".into(),
            },
        });
        let bridge = service.bridge();
        let mut runtime = EmbeddedRuntime::new(bridge.discover_targets());
        let automation = LocalActor::new("automation".into(), ActorClass::EmbeddedAutomation);
        runtime
            .open_session("surface-1", automation.clone(), 100)
            .expect("open session");
        let operation = operation("11111111-1111-1111-1111-111111111111");
        let action = AndroidAction::SetText {
            node_id: "node-3".into(),
            text: "synthetic".into(),
        };
        let payload = serde_json::to_string(&action).expect("serialize action");
        runtime
            .submit_with_payload("surface-1", automation, operation.clone(), 50, payload)
            .expect("submit action");
        let status = runtime
            .execute(&bridge, "surface-1", &operation)
            .expect("dispatch");
        assert_eq!(status.state, OperationState::Completed);
        assert_eq!(status.was_dispatched, WasDispatched::True);

        let observed = service.observed();
        let (operation_id, observed_action) = observed
            .iter()
            .find_map(|request| match request {
                BridgeRequest::Execute {
                    operation_id,
                    action,
                    ..
                } => Some((operation_id.clone(), action.clone())),
                _ => None,
            })
            .expect("the action reached the device seam");
        assert_eq!(operation_id, operation.to_string());
        assert_eq!(observed_action, action);
    }

    #[test]
    fn human_takeover_through_the_real_authenticator_stops_the_operation() {
        let service = TestService::start(|request| match request {
            BridgeRequest::Discover { .. } => discovery_reply(),
            BridgeRequest::Execute { operation_id, .. } => ServiceReply::Pending {
                protocol: BRIDGE_PROTOCOL_VERSION,
                operation_id: operation_id.clone(),
            },
            BridgeRequest::Cancel { operation_id, .. } => ServiceReply::Cancelled {
                protocol: BRIDGE_PROTOCOL_VERSION,
                operation_id: operation_id.clone(),
            },
            BridgeRequest::ReleaseHeldInput { .. } => ServiceReply::Released {
                protocol: BRIDGE_PROTOCOL_VERSION,
                held_input_present: false,
            },
        });
        let bridge = service.bridge();
        let mut runtime = EmbeddedRuntime::new(bridge.discover_targets());
        let automation = LocalActor::new("automation".into(), ActorClass::EmbeddedAutomation);
        runtime
            .open_session("surface-1", automation.clone(), 100)
            .expect("open session");
        let operation = operation("22222222-2222-2222-2222-222222222222");
        let payload = serde_json::to_string(&AndroidAction::TapNode {
            node_id: "node-9".into(),
        })
        .expect("serialize action");
        runtime
            .submit_with_payload("surface-1", automation, operation.clone(), 50, payload)
            .expect("submit action");
        assert_eq!(
            runtime
                .execute(&bridge, "surface-1", &operation)
                .expect("dispatch")
                .state,
            OperationState::Dispatched
        );

        let authenticator = BrokeredLocalIpcAuthenticator::new(StaticBroker {
            evidence: AppPeerEvidence::from_os_peer(7, 7, "install-1"),
            human: HumanPresence::from_os_user_authentication(true, false),
        });
        let contract = HostAppContract::new(
            HostAppIdentity {
                app_id: "emo".into(),
                installation_id: "install-1".into(),
                display_name: "emo".into(),
            },
            ProtocolVersion::new(1, 0),
            &authenticator,
        );
        contract
            .begin_human_takeover(&mut runtime, &bridge, "surface-1", "owner")
            .expect("human takeover");

        let status = runtime.authority().queue("surface-1")[0].status;
        assert_eq!(status.state, OperationState::CancelRequested);
        assert!(status.lease_invalidated);
        assert_eq!(runtime.authority().lease("surface-1"), None);
        let observed = service.observed();
        assert!(observed.iter().any(|request| matches!(
            request,
            BridgeRequest::Cancel { operation_id: cancelled, .. }
                if cancelled == &operation.to_string()
        )));
        assert_eq!(
            runtime.execute(&bridge, "surface-1", &operation),
            Err(AuthorityError::LifecycleFenced)
        );
    }

    #[test]
    fn broker_evidence_derives_the_actor_class_and_rejects_foreign_peers() {
        let same_sandbox = BrokeredLocalIpcAuthenticator::new(StaticBroker {
            evidence: AppPeerEvidence::from_os_peer(9, 9, "install-1"),
            human: HumanPresence::absent(),
        });
        assert_eq!(
            same_sandbox
                .authenticate_app_caller("emo", "install-1", "caller")
                .expect("host app caller")
                .class(),
            ActorClass::HostApp
        );
        assert!(same_sandbox.authenticate_local_human("owner").is_err());

        let foreign_peer = BrokeredLocalIpcAuthenticator::new(StaticBroker {
            evidence: AppPeerEvidence::from_os_peer(10, 9, "install-1"),
            human: HumanPresence::from_os_user_authentication(true, false),
        });
        assert!(
            foreign_peer
                .authenticate_app_caller("emo", "install-1", "caller")
                .is_err()
        );
        assert_eq!(
            foreign_peer
                .authenticate_local_human("owner")
                .expect("os-attested human")
                .class(),
            ActorClass::LocalHuman
        );

        let wrong_installation = BrokeredLocalIpcAuthenticator::new(StaticBroker {
            evidence: AppPeerEvidence::from_os_peer(9, 9, "install-1"),
            human: HumanPresence::absent(),
        });
        assert!(
            wrong_installation
                .authenticate_app_caller("emo", "install-2", "caller")
                .is_err()
        );
    }

    #[test]
    fn peer_credential_broker_reads_the_kernel_uid_not_a_caller_argument() {
        let (left, _right) = std::os::unix::net::UnixStream::pair().expect("socket pair");
        let broker = PeerCredentialBroker::from_accepted_connection(
            &left,
            "install-1",
            HumanPresence::absent(),
        )
        .expect("peer credential broker");
        assert!(broker.evidence().same_sandbox());
        let authenticator = BrokeredLocalIpcAuthenticator::new(broker);
        assert_eq!(
            authenticator
                .authenticate_app_caller("emo", "install-1", "caller")
                .expect("host app caller")
                .class(),
            ActorClass::HostApp
        );
        // A socket credential says nothing about a human.
        assert!(authenticator.authenticate_local_human("owner").is_err());
    }
}
