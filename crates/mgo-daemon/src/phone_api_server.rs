//! Loopback-only phone API listener for the daemon.
//!
//! The transport-free protocol bridge (the closed [`crate::phone_api::PhoneApiRequest`]
//! DTO and [`crate::phone_api::PhoneApiDispatcher`]) lives in
//! [`crate::phone_api`]. This module installs the socket that serves its eight
//! closed routes. Every mutation is delegated to one
//! [`SessionRuntime`](crate::host_runtime::runtime::SessionRuntime); the
//! listener owns no claim, session, lease, fence, idempotency, audit, grant, or
//! human-credential state of its own.
//!
//! The lane is deterministic and device-free. The effect path is the compiled
//! `AndroidInputAdapter` over `MockAndroidTransport`, so no ADB binary, device,
//! emulator, account, credential, or network service is contacted. Phase 1 has
//! no human credential provider for this lane, so a takeover credential that
//! reaches credential verification is refused by the runtime as
//! `broker_unavailable` (earlier prerequisite failures are refused with their
//! own codes); the route is still served and the refusal is a daemon authority
//! decision, not a transport failure.
//!
//! The daemon parses and validates `--phone-api` with the same numeric
//! loopback-only rule the desktop API and the browser console use before this
//! module binds anything. A non-loopback address is refused by the daemon; this
//! module never falls back to a mock authority or to another listener.

use std::{
    io::{BufRead, BufReader, Read, Write},
    net::{TcpListener, TcpStream},
    sync::{Arc, Mutex},
    thread,
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

use mgo_backend_android::{
    ANDROID_PROTOCOL_VERSION, AndroidConnectRequest, MOCK_DEVICE_ID, MockAndroidTransport,
    MockFailure, TransportKind,
};
use mgo_core::{
    peer_ports::{PeerBridgeError, RemotePrincipalRequest},
    phase1::{
        audit::{AuditRecord, AuditSinkState, FenceJournalRecord, FenceJournalState},
        domain::{AuthorityScope, ControlDirection, DeploymentMode, TargetKind},
        error::{ErrorCode, ProtocolError},
        human::{
            ActorIdentity, CredentialExpectation, HumanCredentialError, HumanTakeoverCredential,
            HumanTakeoverVerifier, VerifiedHumanIdentity,
        },
        idempotency::IdempotencyRetention,
        identity::{
            BackendInstanceId, BootId, DeviceId, MonotonicMillis, TargetId, TargetLineageId,
            TimestampMs,
        },
        version::ProtocolVersion,
    },
};
use serde_json::json;

use crate::{
    host_runtime::{
        android::{ANDROID_IO_TIMEOUT, AndroidInputAdapter},
        audit::{AuditService, AuditSink, FenceJournal},
        claim::{
            ClaimAuthenticationRequest, ClaimAuthenticator, ClaimAuthorityConfig,
            ClaimLedgerSnapshot, ClaimLedgerStorage, HostClaimAuthority,
        },
        runtime::{RuntimeConfig, SessionRuntime},
        security::RemotePrincipalAuthenticator,
    },
    phone_api::{
        MAX_PHONE_API_REQUEST_BYTES, MAX_PHONE_API_TIMEOUT_MS, PHONE_API_VERSION, PhoneApiContext,
        PhoneApiDispatcher, PhoneApiError, PhoneApiResponse,
    },
};

/// Default loopback address for `--backend phone` when `--phone-api` is absent.
pub const DEFAULT_PHONE_API_ADDR: &str = "127.0.0.1:8791";
/// The deterministic hosted-lane target. It is the compiled Android mock
/// transport's device, never a real device.
pub const PHONE_DEVICE_ID: &str = MOCK_DEVICE_ID;
/// Hosted-lane authority scope identity. These opaque ids name the one target
/// this listener's runtime owns; they grant no authority by themselves.
pub const PHONE_TARGET_LINEAGE_ID: &str = "phone-lineage-1";
/// See [`PHONE_TARGET_LINEAGE_ID`].
pub const PHONE_TARGET_ID: &str = "phone-target-1";
/// Daemon-owned monotonic clock identity reported in every session.
pub const PHONE_DAEMON_BOOT_ID: &str = "phone-daemon-boot-1";
/// Opaque backend instance identity reported in every session.
pub const PHONE_BACKEND_INSTANCE_ID: &str = "phone-backend-1";

type HostedLaneRuntime = SessionRuntime<PhoneLedger, PhoneAudit, PhoneJournal>;

/// One in-memory, non-durable claim ledger for the hosted lane.
///
/// The store is deliberately not presented as durable: a restart loses claim,
/// fence, and idempotency state. It is the daemon's own authority store, not a
/// caller-visible surface store.
pub struct PhoneLedger {
    snapshot: Mutex<Option<ClaimLedgerSnapshot>>,
}

impl PhoneLedger {
    pub fn new() -> Self {
        Self {
            snapshot: Mutex::new(Some(ClaimLedgerSnapshot::empty(
                IdempotencyRetention::DEFAULT,
            ))),
        }
    }
}

impl Default for PhoneLedger {
    fn default() -> Self {
        Self::new()
    }
}

impl ClaimLedgerStorage for PhoneLedger {
    fn load(
        &self,
    ) -> Result<ClaimLedgerSnapshot, mgo_core::phase1::idempotency::IdempotencyAuthorityError> {
        self.snapshot
            .lock()
            .unwrap()
            .clone()
            .ok_or(mgo_core::phase1::idempotency::IdempotencyAuthorityError::Unavailable)
    }

    fn persist(
        &self,
        snapshot: &ClaimLedgerSnapshot,
    ) -> Result<(), mgo_core::phase1::idempotency::IdempotencyAuthorityError> {
        *self.snapshot.lock().unwrap() = Some(snapshot.clone());
        Ok(())
    }
}

/// One in-memory audit sink for the hosted lane.
pub struct PhoneAudit {
    records: Mutex<Vec<AuditRecord>>,
}

impl PhoneAudit {
    pub fn new() -> Self {
        Self {
            records: Mutex::new(Vec::new()),
        }
    }

    pub fn record_count(&self) -> usize {
        self.records.lock().unwrap().len()
    }
}

impl Default for PhoneAudit {
    fn default() -> Self {
        Self::new()
    }
}

impl AuditSink for PhoneAudit {
    fn append(&self, record: AuditRecord) -> Result<(), ErrorCode> {
        self.records.lock().unwrap().push(record);
        Ok(())
    }

    fn health(&self) -> AuditSinkState {
        AuditSinkState::Available
    }
}

/// One in-memory fence journal for the hosted lane.
pub struct PhoneJournal {
    records: Mutex<Vec<FenceJournalRecord>>,
}

impl PhoneJournal {
    pub fn new() -> Self {
        Self {
            records: Mutex::new(Vec::new()),
        }
    }

    pub fn record_count(&self) -> usize {
        self.records.lock().unwrap().len()
    }
}

impl Default for PhoneJournal {
    fn default() -> Self {
        Self::new()
    }
}

impl FenceJournal for PhoneJournal {
    fn append(&self, record: FenceJournalRecord) -> Result<(), ErrorCode> {
        self.records.lock().unwrap().push(record);
        Ok(())
    }

    fn health(&self) -> FenceJournalState {
        FenceJournalState::Available
    }
}

/// No OS claim-credential provider is installed for the hosted lane.
///
/// The listener is loopback-only and the lane is deterministic. This hook is
/// the OS/IPC authentication seam, not the claim decision: the runtime's own
/// admission rules still validate every claim.
struct HostedLaneClaimAuthenticator;

impl ClaimAuthenticator for HostedLaneClaimAuthenticator {
    fn authenticate(&self, _request: ClaimAuthenticationRequest<'_>) -> Result<(), ErrorCode> {
        Ok(())
    }
}

/// Phase 1 has no human credential provider for the phone lane.
///
/// Every credential that reaches this verifier is refused at the runtime
/// boundary. The takeover route is
/// served and reports a daemon refusal; no grant is created.
struct NoHumanCredentialProvider;

impl HumanTakeoverVerifier for NoHumanCredentialProvider {
    fn verify_and_consume(
        &self,
        _credential: &HumanTakeoverCredential,
        _expected: &CredentialExpectation,
    ) -> Result<VerifiedHumanIdentity, HumanCredentialError> {
        Err(HumanCredentialError::BrokerUnavailable)
    }
}

/// This lane serves no peer bridge.
struct NoRemotePrincipals;

impl RemotePrincipalAuthenticator for NoRemotePrincipals {
    fn attest(&self, _request: &RemotePrincipalRequest) -> Result<ActorIdentity, PeerBridgeError> {
        Err(PeerBridgeError::Internal)
    }
}

/// The daemon's monotonic clock, anchored to the host wall clock at startup.
///
/// The value is monotonic (elapsed time only grows) and is expressed in the
/// same millisecond scale as the wall clock so a same-host caller can derive a
/// bounded deadline without a caller-supplied clock. The daemon still owns and
/// validates every comparison.
struct PhoneApiClock {
    start: Instant,
    anchor_ms: u64,
    last: Mutex<u64>,
}

impl PhoneApiClock {
    fn new() -> Self {
        let anchor_ms = epoch_millis();
        Self {
            start: Instant::now(),
            anchor_ms,
            last: Mutex::new(anchor_ms),
        }
    }

    fn context(&self) -> PhoneApiContext {
        let elapsed = u64::try_from(self.start.elapsed().as_millis()).unwrap_or(u64::MAX);
        let candidate = self.anchor_ms.saturating_add(elapsed);
        let mut last = self.last.lock().unwrap();
        if candidate > *last {
            *last = candidate;
        }
        PhoneApiContext {
            now: MonotonicMillis(*last),
            at: TimestampMs(epoch_millis()),
        }
    }
}

fn epoch_millis() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|elapsed| u64::try_from(elapsed.as_millis()).unwrap_or(u64::MAX))
        .unwrap_or(0)
}

fn hosted_lane_scope() -> AuthorityScope {
    AuthorityScope {
        target_lineage_id: TargetLineageId::new(PHONE_TARGET_LINEAGE_ID)
            .expect("hosted-lane target lineage id satisfies the opaque-id contract"),
        target_id: TargetId::new(PHONE_TARGET_ID)
            .expect("hosted-lane target id satisfies the opaque-id contract"),
        target_kind: TargetKind::ConnectedPhone,
        deployment_mode: DeploymentMode::DesktopInstallation,
        control_direction: ControlDirection::ConnectedPhone,
        device_id: Some(
            DeviceId::new(PHONE_DEVICE_ID)
                .expect("hosted-lane device id satisfies the opaque-id contract"),
        ),
        app_id: None,
        surface_id: None,
        origin_peer_id: None,
        pairing_id: None,
        remote_principal_id: None,
        remote_session_generation: None,
    }
}

fn android_connect_request() -> AndroidConnectRequest {
    AndroidConnectRequest {
        device_id: PHONE_DEVICE_ID.into(),
        transport: TransportKind::Mock,
        endpoint: None,
        expected_protocol_version: ANDROID_PROTOCOL_VERSION.into(),
    }
}

/// The phone API surface: one dispatcher, one daemon clock, one audit sink.
pub struct PhoneApiServer {
    dispatcher: PhoneApiDispatcher<PhoneLedger, PhoneAudit, PhoneJournal>,
    clock: PhoneApiClock,
    audit: Arc<PhoneAudit>,
}

impl PhoneApiServer {
    /// Construct the one hosted-lane authority and its dispatcher.
    ///
    /// A construction failure is fatal: the caller must not substitute a mock
    /// or any other authority.
    pub fn new() -> Result<Self, String> {
        let storage = Arc::new(PhoneLedger::new());
        let authority = Arc::new(HostClaimAuthority::new(
            storage,
            Arc::new(HostedLaneClaimAuthenticator),
            ClaimAuthorityConfig::default(),
        ));
        let audit = Arc::new(PhoneAudit::new());
        let journal = Arc::new(PhoneJournal::new());
        let audit_service = Arc::new(AuditService::new(audit.clone(), journal));
        let transport = Arc::new(MockAndroidTransport::new(MockFailure::None, Duration::ZERO));
        let adapter = Arc::new(
            AndroidInputAdapter::new(transport, android_connect_request(), ANDROID_IO_TIMEOUT)
                .map_err(|error| format!("phone API adapter init failed: {error:?}"))?,
        );
        let runtime = Arc::new(
            HostedLaneRuntime::new(
                RuntimeConfig {
                    authority_scope: hosted_lane_scope(),
                    daemon_boot_id: BootId::new(PHONE_DAEMON_BOOT_ID)
                        .expect("hosted-lane boot id satisfies the opaque-id contract"),
                    backend_instance_id: BackendInstanceId::new(PHONE_BACKEND_INSTANCE_ID)
                        .expect("hosted-lane backend instance id satisfies the opaque-id contract"),
                    protocol_version: ProtocolVersion::CURRENT,
                },
                authority,
                audit_service,
                adapter,
                Arc::new(NoHumanCredentialProvider),
                Arc::new(NoRemotePrincipals),
            )
            .map_err(|error| format!("phone API runtime init failed: {error:?}"))?,
        );
        Ok(Self {
            dispatcher: PhoneApiDispatcher::new(runtime),
            clock: PhoneApiClock::new(),
            audit,
        })
    }

    /// Number of daemon-owned audit records appended so far.
    pub fn audit_record_count(&self) -> usize {
        self.audit.record_count()
    }

    /// Handle one request line and return exactly one JSON reply line.
    pub fn handle_bytes(&self, bytes: &[u8]) -> String {
        let payload = strip_line_ending(bytes);
        if payload.len() > MAX_PHONE_API_REQUEST_BYTES {
            return error_reply(&PhoneApiError::Oversized {
                limit: MAX_PHONE_API_REQUEST_BYTES,
                actual: payload.len(),
            });
        }
        match self.dispatcher.dispatch_json(payload, self.clock.context()) {
            Ok(response) => success_reply(&response),
            Err(error) => error_reply(&error),
        }
    }
}

fn success_reply(response: &PhoneApiResponse) -> String {
    serde_json::to_string(response).unwrap_or_else(|_| {
        error_reply(&PhoneApiError::Protocol(ProtocolError::new(
            ErrorCode::InternalError,
        )))
    })
}

fn error_reply(error: &PhoneApiError) -> String {
    json!({
        "api_version": PHONE_API_VERSION,
        "error": {"code": error.code().as_str()},
    })
    .to_string()
}

fn strip_line_ending(bytes: &[u8]) -> &[u8] {
    let mut end = bytes.len();
    if end > 0 && bytes[end - 1] == b'\n' {
        end -= 1;
    }
    if end > 0 && bytes[end - 1] == b'\r' {
        end -= 1;
    }
    &bytes[..end]
}

/// Serve the phone API until the listener errors. One thread per connection.
pub fn serve(listener: TcpListener, server: Arc<PhoneApiServer>) -> std::io::Result<()> {
    for stream in listener.incoming() {
        let stream = stream?;
        let server = server.clone();
        thread::spawn(move || {
            let _ = handle_connection(stream, &server);
        });
    }
    Ok(())
}

/// Handle one connection until the peer closes or sends an oversized line.
fn handle_connection(stream: TcpStream, server: &PhoneApiServer) -> std::io::Result<()> {
    stream.set_read_timeout(Some(Duration::from_millis(
        MAX_PHONE_API_TIMEOUT_MS + 1_000,
    )))?;
    stream.set_write_timeout(Some(Duration::from_millis(MAX_PHONE_API_TIMEOUT_MS)))?;
    let mut reader = BufReader::new(stream.try_clone()?);
    let mut writer = stream;
    let mut line = Vec::new();
    loop {
        line.clear();
        let read = {
            let mut limited = (&mut reader).take((MAX_PHONE_API_REQUEST_BYTES + 2) as u64);
            limited.read_until(b'\n', &mut line)?
        };
        if read == 0 {
            return Ok(());
        }
        writer.write_all(server.handle_bytes(&line).as_bytes())?;
        writer.write_all(b"\n")?;
        writer.flush()?;
        // The rest of an oversized line was not drained. Close rather than
        // reinterpret its tail as a new request.
        if strip_line_ending(&line).len() > MAX_PHONE_API_REQUEST_BYTES {
            return Ok(());
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::Value;

    fn claim_json(session_id: &str, claim_id: &str, fence_epoch: u64) -> Value {
        json!({
            "api_version": PHONE_API_VERSION,
            "op": "claim_open",
            "request": {
                "device_id": PHONE_DEVICE_ID,
                "session_id": session_id,
                "claim_id": claim_id,
                "actor_id": "actor-1",
                "daemon_instance_id": "daemon-1",
                "os_user_id": "os-user-1",
                "os_session_id": "login-1",
                "transport_generation": 1,
                "fence_epoch": fence_epoch,
                "session_generation": 1,
                "capability_revision": 1,
                "backend_exclusivity": {
                    "evidence_id": "evidence-1",
                    "kind": "mock_contract",
                    "source": "phone-api-server-test",
                    "source_version": "1",
                    "observed_at_ms": 1,
                    "hash": "0".repeat(64),
                    "interpretation": "deterministic hosted-lane evidence"
                }
            }
        })
    }

    fn dispatch(server: &PhoneApiServer, value: &Value) -> Value {
        serde_json::from_str(&server.handle_bytes(&serde_json::to_vec(value).unwrap())).unwrap()
    }

    #[test]
    fn listener_serves_recover_claim_and_dispatch_over_the_dispatcher() {
        let server = PhoneApiServer::new().unwrap();
        let recovered = dispatch(
            &server,
            &json!({"api_version": PHONE_API_VERSION, "op": "recover", "request": {}}),
        );
        assert_eq!(recovered["outcome"]["outcome"], "recovered");

        let claimed = dispatch(&server, &claim_json("session-1", "claim-1", 1));
        assert_eq!(claimed["api_version"], PHONE_API_VERSION);
        assert_eq!(claimed["outcome"]["outcome"], "claim_opened");
        assert_eq!(claimed["outcome"]["session"]["device_id"], PHONE_DEVICE_ID);

        let dispatched = dispatch(
            &server,
            &json!({"api_version": PHONE_API_VERSION, "op": "dispatch_next", "request": {}}),
        );
        assert_eq!(dispatched["outcome"]["outcome"], "dispatched");
        assert!(server.audit_record_count() > 0);
    }

    #[test]
    fn listener_rejects_closed_dto_violations_before_any_authority_change() {
        let server = PhoneApiServer::new().unwrap();

        let mut unknown = claim_json("session-1", "claim-1", 1);
        unknown["request"]["unexpected"] = json!(true);
        assert_eq!(
            dispatch(&server, &unknown)["error"]["code"],
            "invalid_request"
        );

        let mut wrong_version = claim_json("session-1", "claim-1", 1);
        wrong_version["api_version"] = json!("2");
        assert_eq!(
            dispatch(&server, &wrong_version)["error"]["code"],
            "invalid_request"
        );

        let oversized = "x".repeat(MAX_PHONE_API_REQUEST_BYTES + 1);
        let reply: Value =
            serde_json::from_str(&server.handle_bytes(oversized.as_bytes())).unwrap();
        assert_eq!(reply["error"]["code"], "invalid_request");

        // None of the rejected requests created a claim: the same session and
        // claim id open successfully now.
        let claimed = dispatch(&server, &claim_json("session-1", "claim-1", 1));
        assert_eq!(claimed["outcome"]["outcome"], "claim_opened");
    }

    #[test]
    fn hosted_lane_human_takeover_is_served_and_refused_without_a_grant() {
        let server = PhoneApiServer::new().unwrap();
        let claimed = dispatch(&server, &claim_json("session-1", "claim-1", 1));
        let session = &claimed["outcome"]["session"];
        let now = epoch_millis();
        let takeover = json!({
            "api_version": PHONE_API_VERSION,
            "op": "human_takeover",
            "request": {
                "actor": {
                    "actor_class": "ai_or_untrusted_same_user",
                    "actor_id": "actor-1",
                    "harness": null
                },
                "credential": {
                    "credential_id": "credential-1",
                    "issuer": "synthetic-hosted-lane",
                    "subject_actor_id": "human-1",
                    "nonce": "nonce-0000000001",
                    "device_id": PHONE_DEVICE_ID,
                    "session_id": session["session_id"],
                    "claim_id": session["claim_id"],
                    "claim_epoch": session["claim_epoch"],
                    "os_user_id": "os-user-1",
                    "os_session_id": "login-1",
                    "issued_at_ms": now.saturating_sub(1_000),
                    "expires_at_ms": now.saturating_add(1_000),
                    "scope": {"allowed_actions": ["tap"]},
                    "proof": {"kind": "os_attestation", "method": "mock", "attestation": "synthetic"}
                }
            }
        });
        let reply = dispatch(&server, &takeover);
        assert_eq!(reply["outcome"]["outcome"], "human_takeover");
        assert_eq!(reply["outcome"]["decision"]["decision"], "rejected");
        assert_eq!(reply["outcome"]["decision"]["error"], "broker_unavailable");
    }
}
