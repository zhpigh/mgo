//! End-to-end regression for the hosted phone lane's claim-lease renewal.
//!
//! These tests drive the real `mgo-daemon --backend phone` process over its
//! loopback listener, so they would fail if the lane stopped renewing its
//! lease. The lane runs on the mock Android transport: no real device, no
//! ADB binary, no credential, and no device input is involved.
//!
//! The regression they guard: a claim lease is issued for 15 s with a 13 s
//! dispatch-safe window. Without a renewal the lane's session dies at second
//! 13, every later `submit_ai` is refused, and no further claim can be
//! opened — the lane is wedged until the process restarts.

use std::{
    io::{BufRead, BufReader, Write},
    net::TcpStream,
    process::{Child, Command, Stdio},
    thread,
    time::{Duration, Instant},
};

use serde_json::{Value, json};

const DEVICE: &str = "android-mock-1";
const OPERATION_ID: &str = "11111111-1111-1111-1111-111111111111";

/// The hosted lane's lease budget, as the contract declares it.
const EXPIRY_MS: u64 = 15_000;
/// The dispatch-safe point of that lease, before the safety margin.
const DISPATCH_SAFE_MS: u64 = 13_000;

/// A running hosted-lane daemon on an ephemeral loopback port.
struct HostedDaemon {
    child: Child,
    port: u16,
}

impl HostedDaemon {
    fn start() -> Self {
        // Bind an ephemeral port first, then hand it to the daemon, so the
        // test never races another process for a fixed port.
        let port = {
            let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("bind ephemeral port");
            listener.local_addr().expect("read ephemeral port").port()
        };
        let child = Command::new(env!("CARGO_BIN_EXE_mgo-daemon"))
            .args([
                "--backend",
                "phone",
                "--phone-api",
                &format!("127.0.0.1:{port}"),
            ])
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .expect("spawn mgo-daemon");
        let daemon = Self { child, port };
        daemon.wait_until_listening();
        daemon
    }

    fn wait_until_listening(&self) {
        let deadline = Instant::now() + Duration::from_secs(10);
        while Instant::now() < deadline {
            if TcpStream::connect(("127.0.0.1", self.port)).is_ok() {
                return;
            }
            thread::sleep(Duration::from_millis(20));
        }
        panic!("the hosted lane did not listen on port {}", self.port);
    }

    /// Send one request line and read exactly one reply line.
    fn rpc(&self, request: &Value) -> Value {
        let mut stream =
            TcpStream::connect(("127.0.0.1", self.port)).expect("connect to the hosted lane");
        stream
            .set_read_timeout(Some(Duration::from_secs(10)))
            .expect("set read timeout");
        let mut payload = serde_json::to_vec(request).expect("serialize request");
        payload.push(b'\n');
        stream.write_all(&payload).expect("write request");
        let mut reader = BufReader::new(stream);
        let mut line = String::new();
        reader.read_line(&mut line).expect("read reply");
        serde_json::from_str(line.trim()).expect("reply is JSON")
    }
}

impl Drop for HostedDaemon {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

/// The error code of a refusal, or `None` when the call succeeded.
fn error_code(reply: &Value) -> Option<&str> {
    reply["error"]["code"].as_str()
}

/// The outcome tag of a successful reply.
fn outcome_tag(reply: &Value) -> &str {
    reply["outcome"]["outcome"]
        .as_str()
        .expect("an outcome tag")
}

fn claim_request(session_id: &str, claim_id: &str, fence_epoch: u64) -> Value {
    json!({
        "api_version": "2",
        "op": "claim_open",
        "request": {
            "device_id": DEVICE,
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
                "source": "hosted-lane-lease-renewal-test",
                "source_version": "1",
                "observed_at_ms": 1,
                "hash": "0".repeat(64),
                "interpretation": "deterministic hosted-lane evidence"
            }
        }
    })
}

/// One `submit_ai` body bound to `session`.
///
/// The operation id is a UUID because the frozen contract requires that shape
/// for an `OperationId`. The deadline sits inside `timeout_ms`, as the wire
/// contract requires.
fn submit_ai_request(session: &Value) -> Value {
    json!({
        "api_version": "2",
        "op": "submit_ai",
        "request": {
            "operation_id": OPERATION_ID,
            "device_id": DEVICE,
            "authority_scope": {
                "target_lineage_id": "phone-lineage-1",
                "target_id": "phone-target-1",
                "target_kind": "connected_phone",
                "deployment_mode": "desktop_installation",
                "control_direction": "connected_phone",
                "device_id": DEVICE,
                "app_id": null,
                "surface_id": null,
                "origin_peer_id": null,
                "pairing_id": null,
                "remote_principal_id": null,
                "remote_session_generation": null
            },
            "target_id": "phone-target-1",
            "surface_id": null,
            "session_id": session["session_id"],
            "claim_id": session["claim_id"],
            "claim_epoch": session["claim_epoch"],
            "fence_epoch": session["fence_epoch"],
            "actor": {
                "actor_class": "ai_or_untrusted_same_user",
                "actor_id": "actor-1",
                "harness": null
            },
            "action": {"action": "tap", "params": {"x": 3, "y": 4}},
            "preconditions": [{"predicate": {"predicate": "target_available"}}],
            "wait_predicate": null,
            "postconditions": [{"predicate": {"predicate": "target_available"}}],
            "held_inputs": [],
            "deadline": {
                "clock_id": "phone-daemon-boot-1",
                "millis": epoch_millis() + 3_000
            },
            "timeout_ms": 5_000,
            "idempotency_key": "idempotency-1",
            "request_id": "request-1",
            "correlation_id": "correlation-1",
            "cancellation_token": null
        }
    })
}

fn epoch_millis() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|elapsed| elapsed.as_millis() as u64)
        .unwrap_or(0)
}

/// One `human_takeover` body bound to `session`.
///
/// The hosted lane ships no human credential provider, so this credential is
/// always refused. The refusal still proves the lease was valid, because the
/// route validates the lease before it consumes the credential.
fn takeover_request(session: &Value) -> Value {
    let now = epoch_millis();
    json!({
        "api_version": "2",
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
                "nonce": "nonce-000000000001",
                "device_id": DEVICE,
                "session_id": session["session_id"],
                "claim_id": session["claim_id"],
                "claim_epoch": session["claim_epoch"],
                "os_user_id": "os-user-1",
                "os_session_id": "login-1",
                "issued_at_ms": now.saturating_sub(1_000),
                "expires_at_ms": now.saturating_add(1_000),
                "scope": {"allowed_actions": ["tap"]},
                "proof": {
                    "kind": "os_attestation",
                    "method": "mock",
                    "attestation": "synthetic"
                }
            }
        }
    })
}

/// The hosted lane keeps its claim alive past the original lease window.
///
/// Without a renewal the lease dies at the 13 s dispatch-safe point, so this
/// test fails there. It is the regression for the wedge the hosted lane
/// exhibited: the session outlives the original lease, AI work is still
/// admitted, and the lane can still claim and recover.
#[test]
fn the_hosted_lane_keeps_its_claim_alive_past_the_original_lease_window() {
    let daemon = HostedDaemon::start();
    let opened = daemon.rpc(&claim_request("session-1", "claim-1", 1));
    assert_eq!(outcome_tag(&opened), "claim_opened");
    let session = opened["outcome"]["session"].clone();

    // The lane must still admit AI work at the 13 s dispatch-safe point, at
    // the 15 s expiry, and past it. Each probe uses its own idempotency key
    // so it is a fresh admission rather than a duplicate replay.
    for (label, wait) in [
        ("at the 13 s dispatch-safe point", DISPATCH_SAFE_MS),
        ("at the 15 s lease expiry", EXPIRY_MS),
        ("past the original lease window", EXPIRY_MS + 5_000),
    ] {
        thread::sleep(Duration::from_millis(wait));
        let mut request = submit_ai_request(&session);
        request["request"]["idempotency_key"] = json!(format!("key-{wait}"));
        let reply = daemon.rpc(&request);
        assert_eq!(
            error_code(&reply),
            None,
            "submit_ai was refused {label}: {reply}"
        );
        assert_eq!(
            outcome_tag(&reply),
            "ai_admission",
            "submit_ai {label}: {reply}"
        );
    }
}

/// The lane's takeover route still reaches credential verification past the
/// original lease window.
///
/// This is the sharpest discriminator between a live and a dead lease on the
/// hosted lane. The route validates the lease **before** it consumes the
/// credential, so:
///
/// - a live lease is refused `broker_unavailable`, because the hosted lane
///   ships no human credential provider and the refusal is a credential
///   decision, not a lease decision;
/// - a dead lease is refused `stale_claim`, because the lease check fails
///   first and the credential is never consumed.
///
/// Without a renewal the second answer changes to `stale_claim` at the 13 s
/// dispatch-safe point. The hosted lane has no human credential provider, so
/// no grant is ever issued here either way; this asserts the lease is still
/// valid, nothing more.
#[test]
fn the_hosted_lane_still_reaches_credential_verification_after_the_lease_window() {
    let daemon = HostedDaemon::start();
    let opened = daemon.rpc(&claim_request("session-1", "claim-1", 1));
    assert_eq!(outcome_tag(&opened), "claim_opened");
    let session = opened["outcome"]["session"].clone();

    let before = daemon.rpc(&takeover_request(&session));
    assert_eq!(
        before["outcome"]["decision"]["error"], "broker_unavailable",
        "the takeover did not reach credential verification: {before}"
    );

    thread::sleep(Duration::from_millis(EXPIRY_MS + 5_000));

    let after = daemon.rpc(&takeover_request(&session));
    assert_eq!(
        after["outcome"]["decision"]["error"], "broker_unavailable",
        "the takeover stopped reaching credential verification: {after}"
    );
    // The lane must not have degraded into a lease failure.
    assert_ne!(
        after["outcome"]["decision"]["error"], "stale_claim",
        "the lane's lease died: {after}"
    );
}

/// A lane that holds no claim can recover and then claim again.
///
/// This is the recovery path the hosted lane supports: `recover` clears the
/// old authority and the lane then accepts a fresh, typed claim. It is the
/// path a caller uses to reuse a lane whose previous session is gone.
#[test]
fn the_hosted_lane_can_recover_and_then_claim_again() {
    let daemon = HostedDaemon::start();

    let recovered = daemon.rpc(&json!({"api_version": "2", "op": "recover", "request": {}}));
    assert_eq!(
        error_code(&recovered),
        None,
        "recover was refused: {recovered}"
    );
    assert_eq!(outcome_tag(&recovered), "recovered");

    let fresh = daemon.rpc(&claim_request("session-1", "claim-1", 1));
    assert_eq!(
        error_code(&fresh),
        None,
        "the lane could not be claimed after recovery: {fresh}"
    );
    assert_eq!(outcome_tag(&fresh), "claim_opened");
}

/// `recover` on a lane that still holds a live claim is refused, and the
/// refusal leaves the lane in a fail-closed recovering state.
///
/// This is a **pre-existing** limitation of the hosted lane, not a
/// consequence of the lease renewal: `recover` is refused with
/// `invalid_lease` on a freshly started lane too, because
/// `AndroidInputAdapter::bind_recovery` refuses to bind while a binding
/// already exists. The refusal is not clean — `begin_recovery` has already
/// put the authority into the recovering state, so the lane stops accepting
/// AI work afterwards.
///
/// The renewal does not change any of this, and this test does not ask it to:
/// the recovery surface is shared and fixing it is a separate decision. The
/// test pins the current behaviour so the limitation stays visible and is
/// not mistaken for something the renewal introduced or fixed.
#[test]
fn a_refused_recover_leaves_the_hosted_lane_in_a_fail_closed_recovering_state() {
    let daemon = HostedDaemon::start();
    let opened = daemon.rpc(&claim_request("session-1", "claim-1", 1));
    assert_eq!(outcome_tag(&opened), "claim_opened");
    let session = opened["outcome"]["session"].clone();

    // A live claim makes `recover` fail: the adapter still holds the
    // session's binding and refuses a recovery bind.
    let recovered = daemon.rpc(&json!({"api_version": "2", "op": "recover", "request": {}}));
    assert_eq!(
        error_code(&recovered),
        Some("invalid_lease"),
        "recover was not refused as expected: {recovered}"
    );

    // The refusal is fail-closed: the lane no longer admits AI work, and it
    // stays that way. The renewal cannot restore it, because the authority
    // is no longer `Available`.
    let mut request = submit_ai_request(&session);
    request["request"]["idempotency_key"] = json!("key-after-recover");
    let reply = daemon.rpc(&request);
    assert_eq!(
        error_code(&reply),
        Some("ownership_uncertain"),
        "the lane admitted AI work after a refused recover: {reply}"
    );

    // And the lane is still wedged afterwards. This is the shared recovery
    // surface, which this task does not change.
    thread::sleep(Duration::from_millis(EXPIRY_MS));
    let mut later = submit_ai_request(&session);
    later["request"]["idempotency_key"] = json!("key-later");
    let reply = daemon.rpc(&later);
    assert_eq!(
        error_code(&reply),
        Some("ownership_uncertain"),
        "the lane recovered on its own after a refused recover: {reply}"
    );
}
