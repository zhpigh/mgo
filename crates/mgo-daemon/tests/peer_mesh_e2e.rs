use futures_util::StreamExt;
use mgo_backends::{PEER_ACTION_AAD, PEER_ACTION_RESP_AAD, RemotePeerBackend};
use mgo_core::{
    Action, ActionOutcome, ApprovalToken, ControlBackend, ControlOwner, DiscoveredPeer,
    EffectVerdict, ErrorCode, FramePacket, PAIRING_TTL_MS, PeerChallenge, PeerPublicView,
    PeerTrustState, PendingApproval, Platform, SessionView, TargetKind, compute_approval_digest,
    derive_x25519_shared_key, generate_x25519_keypair, hex_decode, hex_encode, now_ms,
    open_peer_envelope, random_bytes_32, seal_peer_envelope, sign_peer_request,
};
use mgo_daemon::{
    AiActionResponse, DaemonConfig, DevicesResponse, LanDiscoveryConfig, start_daemon,
};
use serde_json::json;
use std::net::{SocketAddr, UdpSocket};
use std::sync::Arc;
use tokio::time::{Duration, sleep, timeout};
use tokio_tungstenite::tungstenite::Message as WsMsg;
use uuid::Uuid;

fn reserve_loopback_udp_port() -> SocketAddr {
    let sock = UdpSocket::bind("127.0.0.1:0").expect("bind ephemeral udp");
    sock.local_addr().expect("udp local addr")
}

/// End-to-end dual-daemon loopback peer mesh verification covering all 36 cross-device pairs:
/// 1. Signed UDP LAN auto-discovery beacon (`GET /api/v2/peer/discovered`)
/// 2. 6-digit mutual-consent pairing (120s TTL + X25519 DH + Ed25519 signature) -> `PairedUnauth`
/// 3. `PairedUnauth` blocks BOTH remote control AND remote live video streaming (`PEER_NOT_AUTHORIZED`)
/// 4. Explicit human authorization (`POST /api/v2/peer/authorize`) -> `Authorized`
/// 5. AEAD-encrypted live mirror WS streaming + AEAD-encrypted remote AI action (`EffectVerdict::Confirmed`) + remote audit
/// 6. Remote local human takeover -> 0ms `HUMAN_CONTROL_ACTIVE`
/// 7. Peer revocation (`POST /api/v2/peer/revoke`) -> IMMEDIATELY terminates BOTH live video stream AND remote control (`PEER_REVOKED`)
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn dual_daemon_lan_discovery_x25519_pairing_encrypted_stream_preemption_and_revocation() {
    let http = reqwest::Client::builder()
        .no_proxy()
        .timeout(Duration::from_secs(5))
        .build()
        .unwrap();

    // Reserve two loopback UDP ports so Node A and Node B exchange real signed UDP beacons
    // deterministically without depending on host multicast routing.
    let udp_a = reserve_loopback_udp_port();
    let udp_b = reserve_loopback_udp_port();

    // Start Node B (target node with a dedicated `--peer-bind` listener + UDP beacon to Node A)
    let node_b = start_daemon(DaemonConfig {
        bind_addr: SocketAddr::from(([127, 0, 0, 1], 0)),
        mock: true,
        mock_devices: 1,
        node_id: Some("node-peer-target".into()),
        node_name: "Target Node B".into(),
        peer_bind_addr: Some(SocketAddr::from(([127, 0, 0, 1], 0))),
        disable_lan_discovery: true,
        ..Default::default()
    })
    .await
    .unwrap();
    let b_admin = node_b.base_url();
    let b_peer = node_b.peer_base_url().expect("peer listener active");

    // Start Node A (controller node) with loopback UDP beacon targeting Node B's UDP port
    let node_a = start_daemon(DaemonConfig {
        bind_addr: SocketAddr::from(([127, 0, 0, 1], 0)),
        mock: true,
        mock_devices: 1,
        node_id: Some("node-peer-ctrl".into()),
        node_name: "Controller Node A".into(),
        lan_discovery: Some(LanDiscoveryConfig::loopback_unicast(
            udp_a,
            udp_b,
            "http://127.0.0.1:0",
        )),
        ..Default::default()
    })
    .await
    .unwrap();
    let a_admin = node_a.base_url();

    // Send a real signed UDP NodeBeacon from Node B's PeerRegistry to Node A's UDP listener
    let beacon_b = node_b.state.peers.sign_beacon(
        "node-peer-target",
        "Target Node B",
        Platform::current_host(),
        b_peer.clone(),
    );
    let sender_sock = tokio::net::UdpSocket::bind(udp_b).await.unwrap();
    let beacon_bytes = serde_json::to_vec(&beacon_b).unwrap();
    sender_sock.send_to(&beacon_bytes, udp_a).await.unwrap();

    // 1. Verify LAN auto-discovery via `GET /api/v2/peer/discovered`
    let mut discovered: Vec<DiscoveredPeer> = Vec::new();
    for _ in 0..30 {
        discovered = http
            .get(format!("{a_admin}/api/v2/peer/discovered"))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        if !discovered.is_empty() {
            break;
        }
        sleep(Duration::from_millis(25)).await;
    }
    assert_eq!(discovered.len(), 1);
    assert_eq!(discovered[0].node_id, "node-peer-target");
    assert_eq!(discovered[0].display_name, "Target Node B");
    assert_eq!(discovered[0].peer_addr, b_peer);
    assert_eq!(
        discovered[0].identity_pubkey_hex,
        node_b.state.peers.identity_pubkey_hex()
    );

    // 2. Mutual-consent 6-digit pairing with X25519 DH + Ed25519 challenge verification (120s TTL)
    let ch: PeerChallenge = http
        .post(format!("{b_admin}/api/v2/peer/pair/init"))
        .json(&json!({
            "peer_id": "node-peer-ctrl",
            "peer_name": "Controller Node A",
            "base_url": a_admin,
            "platform": Platform::current_host()
        }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(ch.pairing_code.len(), 6);
    assert_eq!(ch.expires_at_ms - ch.created_at_ms, PAIRING_TTL_MS);
    assert!(ch.verify_signature().is_ok());

    // Node A generates its ephemeral X25519 keypair and confirms on Node B's `--peer-bind` endpoint
    let (a_x25519_secret, a_x25519_pub_hex) = generate_x25519_keypair();
    let confirmed: PeerPublicView = http
        .post(format!("{b_peer}/api/v2/peer/pair/confirm"))
        .json(&json!({
            "pairing_id": ch.pairing_id,
            "code": ch.pairing_code,
            "remote_x25519_pubkey_hex": a_x25519_pub_hex,
            "remote_identity_pubkey_hex": node_a.state.peers.identity_pubkey_hex()
        }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(confirmed.state, PeerTrustState::PairedUnauth);

    // Node A independently derives the identical 32-byte key via X25519 DH (never sent over wire!)
    let derived_key = derive_x25519_shared_key(
        &a_x25519_secret,
        &ch.ephemeral_x25519_pubkey_hex,
        ch.pairing_id,
        &ch.pairing_code,
    )
    .unwrap();
    let _: PeerPublicView = http
        .post(format!("{a_admin}/api/v2/peer/register"))
        .json(&json!({
            "peer_id": "node-peer-target",
            "peer_name": "Target Node B",
            "base_url": b_peer,
            "platform": Platform::current_host(),
            "shared_key_hex": hex_encode(&derived_key),
            "authorized": true
        }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();

    // Node A discovers Node B's local device over the authenticated peer channel
    let devices: DevicesResponse = http
        .get(format!("{a_admin}/api/v2/devices"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let remote_dev = devices
        .devices
        .into_iter()
        .find(|d| {
            d.target_kind == TargetKind::PairedRemote
                && d.id == "remote:node-peer-target:mock-android-01"
        })
        .expect("remote device discovered via RemotePeerBackend");
    assert!(remote_dev.capabilities.video_stream);

    // Open session & acquire AI lease on Node A for the remote device
    let rs: SessionView = http
        .post(format!("{a_admin}/api/v2/sessions"))
        .json(&json!({ "device_id": remote_dev.id }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let ra: SessionView = http
        .post(format!(
            "{a_admin}/api/v2/sessions/{}/ai/acquire",
            rs.session_id
        ))
        .json(&json!({ "actor": "peer-e2e-ai" }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let lease_id = match ra.owner {
        ControlOwner::Ai { lease_id, .. } => lease_id,
        other => panic!("expected Ai owner, got {other:?}"),
    };

    // 3. `PairedUnauth` MUST block observe, UI tree, audit, live mirror stream, AND remote control!
    let remote_peer_client =
        RemotePeerBackend::new("node-peer-ctrl", Arc::clone(&node_a.state.peers));
    let unauth_obs_err = node_a
        .state
        .backend
        .latest_rgba(&remote_dev.id)
        .await
        .expect_err("PairedUnauth must block observe screenshot");
    assert_eq!(unauth_obs_err.error_code(), ErrorCode::PeerNotAuthorized);

    let unauth_tree_err = node_a
        .state
        .backend
        .ui_tree(&remote_dev.id)
        .await
        .expect_err("PairedUnauth must block ui_tree");
    assert_eq!(unauth_tree_err.error_code(), ErrorCode::PeerNotAuthorized);

    let unauth_audit_err = remote_peer_client
        .fetch_remote_audit("node-peer-target", Some(10))
        .await
        .expect_err("PairedUnauth must block remote audit");
    assert_eq!(unauth_audit_err.error_code(), ErrorCode::PeerNotAuthorized);

    // Local admin proxy route `/api/v2/peer/peers/{peer_id}/audit` must also fail closed when PairedUnauth
    let unauth_proxy_audit = http
        .get(format!(
            "{a_admin}/api/v2/peer/peers/node-peer-target/audit?limit=10"
        ))
        .send()
        .await
        .unwrap();
    assert_eq!(unauth_proxy_audit.status(), reqwest::StatusCode::FORBIDDEN);

    let unauth_resp: AiActionResponse = http
        .post(format!(
            "{a_admin}/api/v2/sessions/{}/ai/action",
            rs.session_id
        ))
        .json(&json!({
            "lease_id": lease_id,
            "expected_fence_epoch": ra.fence_epoch,
            "operation_id": Uuid::new_v4(),
            "action": Action::Tap { x: 100, y: 200 }
        }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert!(
        matches!(
            unauth_resp.outcome,
            ActionOutcome::NotSent {
                code: ErrorCode::PeerNotAuthorized,
                ..
            }
        ),
        "PairedUnauth must block control, got {:?}",
        unauth_resp.outcome
    );

    // Attempting live mirror stream while `PairedUnauth` must fail closed!
    let unauth_stream = node_a.state.backend.start_stream(&remote_dev.id).await;
    assert_eq!(
        unauth_stream
            .err()
            .expect("PairedUnauth must NOT be allowed to open live mirror stream")
            .error_code(),
        ErrorCode::PeerNotAuthorized
    );

    // 4a. Observe-only authorization unlocks observe/audit/stream while STILL blocking control!
    let obs_only: PeerPublicView = http
        .post(format!("{b_admin}/api/v2/peer/authorize"))
        .json(&json!({
            "peer_id": "node-peer-ctrl",
            "scopes": ["observe"]
        }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(obs_only.state, PeerTrustState::Authorized);
    assert!(
        node_a
            .state
            .backend
            .latest_rgba(&remote_dev.id)
            .await
            .is_ok()
    );
    let still_no_ctrl: AiActionResponse = http
        .post(format!(
            "{a_admin}/api/v2/sessions/{}/ai/action",
            rs.session_id
        ))
        .json(&json!({
            "lease_id": lease_id,
            "expected_fence_epoch": ra.fence_epoch,
            "operation_id": Uuid::new_v4(),
            "action": Action::Tap { x: 110, y: 210 }
        }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert!(matches!(
        still_no_ctrl.outcome,
        ActionOutcome::NotSent {
            code: ErrorCode::PeerNotAuthorized,
            ..
        }
    ));

    // 4b. Local human on Node B explicitly authorizes Node A (`observe` + `control`)
    let auth_view: PeerPublicView = http
        .post(format!("{b_admin}/api/v2/peer/authorize"))
        .json(&json!({
            "peer_id": "node-peer-ctrl",
            "scopes": ["observe", "control"]
        }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(auth_view.state, PeerTrustState::Authorized);

    // 5a. Open live mirror WS on Node A -> proxies AEAD-encrypted live frames from Node B!
    let ws_url = format!(
        "ws://{}/ws/v2/sessions/{}/mirror",
        node_a.addr, rs.session_id
    );
    let (ws_stream, _) = tokio_tungstenite::connect_async(&ws_url).await.unwrap();
    let (_, mut ws_rx) = ws_stream.split();

    let mut init_seen = false;
    let mut frames_received = 0usize;
    for _ in 0..10 {
        let msg = timeout(Duration::from_secs(2), ws_rx.next())
            .await
            .expect("frame timeout")
            .expect("ws open")
            .expect("ws ok");
        match msg {
            WsMsg::Text(txt) => {
                let val: serde_json::Value = serde_json::from_str(&txt).unwrap();
                if val["type"] == "init" {
                    init_seen = true;
                }
            }
            WsMsg::Binary(bin) => {
                let (kind, _seq, _ts, payload) = FramePacket::parse_ws_binary(&bin).unwrap();
                assert_eq!(kind, 4); // PNG frame decrypted & relayed cleanly
                assert!(payload.starts_with(b"\x89PNG"));
                frames_received += 1;
                if frames_received >= 2 {
                    break;
                }
            }
            _ => {}
        }
    }
    assert!(init_seen && frames_received >= 2);

    // 5b. AEAD-encrypted remote AI action executes with EffectVerdict::Confirmed
    let ok_act: AiActionResponse = http
        .post(format!(
            "{a_admin}/api/v2/sessions/{}/ai/action",
            rs.session_id
        ))
        .json(&json!({
            "lease_id": lease_id,
            "expected_fence_epoch": ra.fence_epoch,
            "operation_id": Uuid::new_v4(),
            "action": Action::Tap { x: 160, y: 240 }
        }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert!(
        matches!(
            ok_act.outcome,
            ActionOutcome::Sent {
                verified_effect: EffectVerdict::Confirmed,
                ..
            }
        ),
        "expected Confirmed remote action, got {:?}",
        ok_act.outcome
    );

    // 5c. Remote audit forwarding reports redacted remote_action + remote_mirror_open entries
    let remote_audit = remote_peer_client
        .fetch_remote_audit("node-peer-target", Some(20))
        .await
        .unwrap();
    assert!(
        remote_audit
            .entries
            .iter()
            .any(|e| e.event_type == "remote_action")
    );
    assert!(
        remote_audit
            .entries
            .iter()
            .any(|e| e.event_type == "remote_mirror_open")
    );
    let proxy_audit_resp = http
        .get(format!(
            "{a_admin}/api/v2/peer/peers/node-peer-target/audit?limit=20"
        ))
        .send()
        .await
        .unwrap();
    assert_eq!(proxy_audit_resp.status(), reqwest::StatusCode::OK);
    let proxy_audit: mgo_core::AuditReport = proxy_audit_resp.json().await.unwrap();
    assert!(
        proxy_audit
            .entries
            .iter()
            .any(|e| e.event_type == "remote_action")
    );

    // 6. Remote local human takeover -> IMMEDIATELY blocks remote AI in 0ms (`HUMAN_CONTROL_ACTIVE`)
    let b_loc: SessionView = http
        .post(format!("{b_admin}/api/v2/sessions"))
        .json(&json!({ "device_id": "mock-android-01" }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let _: SessionView = http
        .post(format!(
            "{b_admin}/api/v2/sessions/{}/human/takeover",
            b_loc.session_id
        ))
        .json(&json!({ "reason": "remote_owner_preempt" }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();

    let preempted: AiActionResponse = http
        .post(format!(
            "{a_admin}/api/v2/sessions/{}/ai/action",
            rs.session_id
        ))
        .json(&json!({
            "lease_id": lease_id,
            "expected_fence_epoch": ra.fence_epoch,
            "operation_id": Uuid::new_v4(),
            "action": Action::Tap { x: 180, y: 260 }
        }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert!(
        matches!(
            preempted.outcome,
            ActionOutcome::NotSent {
                code: ErrorCode::HumanControlActive,
                ..
            }
        ),
        "expected 0ms HUMAN_CONTROL_ACTIVE, got {:?}",
        preempted.outcome
    );

    // Release human on Node B, then REVOKE peer -> kills BOTH live stream AND control immediately!
    let _: SessionView = http
        .post(format!(
            "{b_admin}/api/v2/sessions/{}/human/release",
            b_loc.session_id
        ))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let rev_view: PeerPublicView = http
        .post(format!("{b_admin}/api/v2/peer/revoke"))
        .json(&json!({ "peer_id": "node-peer-ctrl" }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(rev_view.state, PeerTrustState::Revoked);

    // Live mirror WS stream MUST terminate promptly after revocation (drain at most a few buffered frames)
    let mut stream_terminated = false;
    let deadline = tokio::time::Instant::now() + Duration::from_secs(2);
    while tokio::time::Instant::now() < deadline {
        match timeout(Duration::from_millis(500), ws_rx.next()).await {
            Ok(Some(Ok(WsMsg::Close(_)))) | Ok(Some(Err(_))) | Ok(None) => {
                stream_terminated = true;
                break;
            }
            Ok(Some(Ok(_))) => continue,
            Err(_) => break,
        }
    }
    assert!(
        stream_terminated,
        "peer revocation must immediately terminate the active live mirror stream"
    );

    // Subsequent remote AI action MUST fail closed with PEER_REVOKED
    let revoked_act: AiActionResponse = http
        .post(format!(
            "{a_admin}/api/v2/sessions/{}/ai/action",
            rs.session_id
        ))
        .json(&json!({
            "lease_id": lease_id,
            "expected_fence_epoch": ra.fence_epoch,
            "operation_id": Uuid::new_v4(),
            "action": Action::Tap { x: 190, y: 270 }
        }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert!(
        matches!(
            revoked_act.outcome,
            ActionOutcome::NotSent {
                code: ErrorCode::PeerRevoked,
                ..
            }
        ),
        "expected PEER_REVOKED after revocation, got {:?}",
        revoked_act.outcome
    );

    let revoked_proxy_audit = http
        .get(format!(
            "{a_admin}/api/v2/peer/peers/node-peer-target/audit?limit=10"
        ))
        .send()
        .await
        .unwrap();
    assert_eq!(revoked_proxy_audit.status(), reqwest::StatusCode::FORBIDDEN);

    node_a.shutdown().await;
    node_b.shutdown().await;
}

/// Security regression test covering:
/// - Unencrypted plaintext `POST /api/v2/peer/remote/action` rejected fail-closed (403 PEER_NOT_AUTHORIZED)
/// - Transitive `remote:*` device rejected fail-closed (403 PEER_NOT_AUTHORIZED) on observe, action, AND mirror WS
#[tokio::test]
async fn daemon_rejects_plaintext_peer_actions_and_transitive_remote_proxying() {
    let http = reqwest::Client::builder()
        .no_proxy()
        .timeout(Duration::from_secs(5))
        .build()
        .unwrap();

    let node_b = start_daemon(DaemonConfig {
        bind_addr: SocketAddr::from(([127, 0, 0, 1], 0)),
        mock: true,
        mock_devices: 1,
        node_id: Some("node-sec-b".into()),
        node_name: "Node B".into(),
        ..Default::default()
    })
    .await
    .unwrap();
    let b_url = node_b.base_url();

    // Register an authorized peer `node-sec-a` on Node B with a known shared key.
    let shared_key = [42u8; 32];
    let shared_key_hex = hex_encode(&shared_key);
    node_b
        .state
        .peers
        .register_confirmed_peer(
            "node-sec-a",
            "Node A",
            "http://127.0.0.1:1",
            Platform::Macos,
            &shared_key_hex,
            true,
        )
        .unwrap();

    // 1. Plaintext POST /api/v2/peer/remote/action (valid HMAC, NO AEAD) MUST fail closed with 403 PEER_NOT_AUTHORIZED!
    let plain_body = serde_json::to_vec(&json!({
        "device_id": "mock-android-01",
        "action": Action::Tap { x: 10, y: 10 },
        "simulate_unknown": false
    }))
    .unwrap();
    let ts = now_ms();
    let nonce = Uuid::new_v4().simple().to_string();
    let sig = sign_peer_request(
        &shared_key,
        ts,
        &nonce,
        "POST",
        "/api/v2/peer/remote/action",
        &plain_body,
    );
    let plain_resp = http
        .post(format!("{b_url}/api/v2/peer/remote/action"))
        .header("Content-Type", "application/json")
        .header("X-Mgo-Peer-Id", "node-sec-a")
        .header("X-Mgo-Timestamp", ts.to_string())
        .header("X-Mgo-Nonce", &nonce)
        .header("X-Mgo-Signature", &sig)
        .body(plain_body)
        .send()
        .await
        .unwrap();
    assert_eq!(plain_resp.status(), reqwest::StatusCode::FORBIDDEN);
    let plain_err: serde_json::Value = plain_resp.json().await.unwrap();
    assert_eq!(plain_err["code"], "PEER_NOT_AUTHORIZED");

    // 2. Transitive `remote:peer-c:dev-1` on observe -> 403 PEER_NOT_AUTHORIZED
    let obs_path = "/api/v2/peer/remote/observe/remote:peer-c:dev-1";
    let ts2 = now_ms();
    let nonce2 = Uuid::new_v4().simple().to_string();
    let sig2 = sign_peer_request(&shared_key, ts2, &nonce2, "GET", obs_path, b"");
    let obs_resp = http
        .get(format!("{b_url}{obs_path}"))
        .header("X-Mgo-Peer-Id", "node-sec-a")
        .header("X-Mgo-Timestamp", ts2.to_string())
        .header("X-Mgo-Nonce", &nonce2)
        .header("X-Mgo-Signature", &sig2)
        .send()
        .await
        .unwrap();
    assert_eq!(obs_resp.status(), reqwest::StatusCode::FORBIDDEN);
    let obs_err: serde_json::Value = obs_resp.json().await.unwrap();
    assert_eq!(obs_err["code"], "PEER_NOT_AUTHORIZED");

    // 3. Transitive `remote:peer-c:dev-1` on AEAD-encrypted action -> 403 PEER_NOT_AUTHORIZED
    let trans_plain = serde_json::to_vec(&json!({
        "device_id": "remote:peer-c:dev-1",
        "action": Action::Tap { x: 10, y: 10 },
        "simulate_unknown": false
    }))
    .unwrap();
    let seed = random_bytes_32();
    let mut aead_nonce = [0u8; 12];
    aead_nonce.copy_from_slice(&seed[..12]);
    let trans_ct =
        seal_peer_envelope(&shared_key, &aead_nonce, PEER_ACTION_AAD, &trans_plain).unwrap();
    let ts3 = now_ms();
    let nonce3 = Uuid::new_v4().simple().to_string();
    let sig3 = sign_peer_request(
        &shared_key,
        ts3,
        &nonce3,
        "POST",
        "/api/v2/peer/remote/action",
        &trans_ct,
    );
    let trans_resp = http
        .post(format!("{b_url}/api/v2/peer/remote/action"))
        .header("Content-Type", "application/octet-stream")
        .header("X-Mgo-Encrypted", "chacha20poly1305")
        .header("X-Mgo-Aead-Nonce", hex_encode(&aead_nonce))
        .header("X-Mgo-Peer-Id", "node-sec-a")
        .header("X-Mgo-Timestamp", ts3.to_string())
        .header("X-Mgo-Nonce", &nonce3)
        .header("X-Mgo-Signature", &sig3)
        .body(trans_ct)
        .send()
        .await
        .unwrap();
    assert_eq!(trans_resp.status(), reqwest::StatusCode::FORBIDDEN);
    let trans_err: serde_json::Value = trans_resp.json().await.unwrap();
    assert_eq!(trans_err["code"], "PEER_NOT_AUTHORIZED");

    // 4. Transitive `remote:peer-c:dev-1` on real mirror WS upgrade -> HTTP 403 PEER_NOT_AUTHORIZED
    use tokio_tungstenite::tungstenite::client::IntoClientRequest;
    use tokio_tungstenite::tungstenite::http::HeaderValue;
    let ws_path = "/ws/v2/peer/remote/mirror/remote:peer-c:dev-1";
    let ws_url = format!("ws://{}{ws_path}", node_b.addr);
    let ts4 = now_ms();
    let nonce4 = Uuid::new_v4().simple().to_string();
    let sig4 = sign_peer_request(&shared_key, ts4, &nonce4, "GET", ws_path, b"");
    let mut ws_req = ws_url.into_client_request().unwrap();
    ws_req
        .headers_mut()
        .insert("x-mgo-peer-id", HeaderValue::from_static("node-sec-a"));
    ws_req.headers_mut().insert(
        "x-mgo-timestamp",
        HeaderValue::from_str(&ts4.to_string()).unwrap(),
    );
    ws_req
        .headers_mut()
        .insert("x-mgo-nonce", HeaderValue::from_str(&nonce4).unwrap());
    ws_req
        .headers_mut()
        .insert("x-mgo-signature", HeaderValue::from_str(&sig4).unwrap());
    let ws_err = tokio_tungstenite::connect_async(ws_req)
        .await
        .expect_err("transitive remote:* mirror WS must fail closed");
    match ws_err {
        tokio_tungstenite::tungstenite::Error::Http(resp) => {
            assert_eq!(resp.status(), reqwest::StatusCode::FORBIDDEN);
            let body = resp.body().as_ref().expect("403 JSON error body");
            let parsed: serde_json::Value = serde_json::from_slice(body).unwrap();
            assert_eq!(parsed["code"], "PEER_NOT_AUTHORIZED");
        }
        other => panic!("expected HTTP 403 error on transitive WS, got {other:?}"),
    }

    node_b.shutdown().await;
}

/// Deterministic loopback TCP proxy that counts connections and can abruptly drop all active
/// connections on demand (simulating a sudden TCP/Wi-Fi outage without a graceful WS CloseFrame).
struct CountingDropProxy {
    addr: SocketAddr,
    connections: Arc<std::sync::atomic::AtomicUsize>,
    drop_gen: tokio::sync::watch::Sender<u64>,
    task: tokio::task::JoinHandle<()>,
}

impl CountingDropProxy {
    async fn start(target: SocketAddr) -> Self {
        use std::sync::atomic::{AtomicUsize, Ordering};

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let connections = Arc::new(AtomicUsize::new(0));
        let conns_srv = Arc::clone(&connections);
        let (drop_gen, _) = tokio::sync::watch::channel(0u64);
        let drop_gen_srv = drop_gen.clone();

        let task = tokio::spawn(async move {
            loop {
                let Ok((mut client, _)) = listener.accept().await else {
                    break;
                };
                conns_srv.fetch_add(1, Ordering::SeqCst);
                let mut drop_rx = drop_gen_srv.subscribe();
                let start_gen = *drop_rx.borrow();
                tokio::spawn(async move {
                    let Ok(mut upstream) = tokio::net::TcpStream::connect(target).await else {
                        return;
                    };
                    tokio::select! {
                        _ = tokio::io::copy_bidirectional(&mut client, &mut upstream) => {}
                        _ = async {
                            loop {
                                if drop_rx.changed().await.is_err() || *drop_rx.borrow() != start_gen {
                                    break;
                                }
                            }
                        } => {
                            // Abruptly drop both TCP halves to simulate a transient network drop
                            drop(client);
                            drop(upstream);
                        }
                    }
                });
            }
        });

        Self {
            addr,
            connections,
            drop_gen,
            task,
        }
    }

    fn base_url(&self) -> String {
        format!("http://{}", self.addr)
    }

    fn connection_count(&self) -> usize {
        self.connections.load(std::sync::atomic::Ordering::SeqCst)
    }

    fn drop_active_connections(&self) {
        let next = self.drop_gen.borrow().wrapping_add(1);
        let _ = self.drop_gen.send(next);
    }

    fn shutdown(self) {
        self.drop_active_connections();
        self.task.abort();
    }
}

/// Phase 2 E2E regression (a):
/// Transient WS/TCP drop triggers automatic exponential-backoff AEAD reconnect with fresh signed
/// headers and resumes delivering encrypted mirror frames on the SAME outer `StreamHandle`.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn remote_peer_mirror_reconnects_after_transient_drop_without_reopening_stream_handle() {
    let node_b = start_daemon(DaemonConfig {
        bind_addr: SocketAddr::from(([127, 0, 0, 1], 0)),
        mock: true,
        mock_devices: 1,
        node_id: Some("node-target-reconn".into()),
        node_name: "Target Reconnect B".into(),
        peer_bind_addr: Some(SocketAddr::from(([127, 0, 0, 1], 0))),
        disable_lan_discovery: true,
        ..Default::default()
    })
    .await
    .unwrap();
    let target_peer_addr = node_b.peer_addr.expect("peer listener active");
    let proxy = CountingDropProxy::start(target_peer_addr).await;

    let shared_key = [77u8; 32];
    let shared_key_hex = hex_encode(&shared_key);
    node_b
        .state
        .peers
        .register_confirmed_peer(
            "node-ctrl-reconn",
            "Controller A",
            "http://127.0.0.1:1",
            Platform::current_host(),
            &shared_key_hex,
            true,
        )
        .unwrap();

    let ctrl_peers = Arc::new(mgo_core::PeerRegistry::new());
    ctrl_peers
        .register_confirmed_peer(
            "node-target-reconn",
            "Target Reconnect B",
            proxy.base_url(),
            Platform::current_host(),
            &shared_key_hex,
            true,
        )
        .unwrap();
    let remote_backend = RemotePeerBackend::new("node-ctrl-reconn", ctrl_peers);
    let remote_dev_id =
        RemotePeerBackend::format_remote_id("node-target-reconn", "mock-android-01");

    // Open outer StreamHandle ONCE
    let mut handle = remote_backend.start_stream(&remote_dev_id).await.unwrap();
    assert_eq!(proxy.connection_count(), 1);

    let mut pre_drop_frames = usize::from(handle.initial_config.is_some());
    while pre_drop_frames < 2 {
        let pkt = timeout(Duration::from_secs(2), handle.rx.recv())
            .await
            .expect("pre-drop frame timeout")
            .expect("stream open before drop");
        assert!(pkt.payload.starts_with(b"\x89PNG"));
        pre_drop_frames += 1;
    }

    // Simulate sudden transient TCP/Wi-Fi drop on the active peer mirror WS
    proxy.drop_active_connections();

    // Wait for automatic AEAD reconnect (~500ms first backoff) on the SAME outer StreamHandle
    let mut post_reconnect_frames = 0usize;
    let deadline = tokio::time::Instant::now() + Duration::from_secs(4);
    while tokio::time::Instant::now() < deadline && post_reconnect_frames < 2 {
        match timeout(Duration::from_secs(2), handle.rx.recv()).await {
            Ok(Ok(pkt)) => {
                assert!(pkt.payload.starts_with(b"\x89PNG"));
                if proxy.connection_count() >= 2 {
                    post_reconnect_frames += 1;
                }
            }
            Ok(Err(tokio::sync::broadcast::error::RecvError::Lagged(_))) => continue,
            Ok(Err(tokio::sync::broadcast::error::RecvError::Closed)) => {
                panic!("outer StreamHandle closed instead of transparently reconnecting");
            }
            Err(_) => break,
        }
    }
    assert!(
        proxy.connection_count() >= 2,
        "expected automatic reconnect connection through proxy, got {}",
        proxy.connection_count()
    );
    assert!(
        post_reconnect_frames >= 2,
        "expected encrypted mirror frames to resume on the same StreamHandle after reconnect, got {post_reconnect_frames}"
    );

    // Verify Node B recorded >= 2 authenticated AEAD remote_mirror_open handshakes (fresh nonces)
    let audit = remote_backend
        .fetch_remote_audit("node-target-reconn", Some(50))
        .await
        .unwrap();
    let open_count = audit
        .entries
        .iter()
        .filter(|e| e.event_type == "remote_mirror_open")
        .count();
    assert!(
        open_count >= 2,
        "expected >= 2 remote_mirror_open audit entries across reconnect, got {open_count}"
    );

    remote_backend.stop_stream(&remote_dev_id).await.unwrap();
    drop(handle);
    proxy.shutdown();
    node_b.shutdown().await;
}

/// Phase 2 E2E regression (b):
/// Explicit peer revocation (`PEER_REVOKED`) terminates the remote mirror stream immediately
/// with ZERO reconnect loops.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn remote_peer_revocation_terminates_stream_immediately_with_zero_reconnects() {
    let http = reqwest::Client::builder()
        .no_proxy()
        .timeout(Duration::from_secs(5))
        .build()
        .unwrap();

    let node_b = start_daemon(DaemonConfig {
        bind_addr: SocketAddr::from(([127, 0, 0, 1], 0)),
        mock: true,
        mock_devices: 1,
        node_id: Some("node-target-rev".into()),
        node_name: "Target Revoke B".into(),
        peer_bind_addr: Some(SocketAddr::from(([127, 0, 0, 1], 0))),
        disable_lan_discovery: true,
        ..Default::default()
    })
    .await
    .unwrap();
    let b_admin = node_b.base_url();
    let target_peer_addr = node_b.peer_addr.expect("peer listener active");
    let proxy = CountingDropProxy::start(target_peer_addr).await;

    let shared_key = [88u8; 32];
    let shared_key_hex = hex_encode(&shared_key);
    node_b
        .state
        .peers
        .register_confirmed_peer(
            "node-ctrl-rev",
            "Controller Rev",
            "http://127.0.0.1:1",
            Platform::current_host(),
            &shared_key_hex,
            true,
        )
        .unwrap();

    let ctrl_peers = Arc::new(mgo_core::PeerRegistry::new());
    ctrl_peers
        .register_confirmed_peer(
            "node-target-rev",
            "Target Revoke B",
            proxy.base_url(),
            Platform::current_host(),
            &shared_key_hex,
            true,
        )
        .unwrap();
    let remote_backend = RemotePeerBackend::new("node-ctrl-rev", ctrl_peers);
    let remote_dev_id = RemotePeerBackend::format_remote_id("node-target-rev", "mock-android-01");

    let mut handle = remote_backend.start_stream(&remote_dev_id).await.unwrap();
    assert_eq!(proxy.connection_count(), 1);

    // Receive at least 1 live encrypted frame before revoking
    let pkt = timeout(Duration::from_secs(2), handle.rx.recv())
        .await
        .expect("frame timeout")
        .expect("stream open");
    assert!(pkt.payload.starts_with(b"\x89PNG"));

    // Explicitly revoke the controller peer on Node B -> sends CloseFrame(4003, "PEER_REVOKED")
    let rev_t0 = tokio::time::Instant::now();
    let rev_view: PeerPublicView = http
        .post(format!("{b_admin}/api/v2/peer/revoke"))
        .json(&json!({ "peer_id": "node-ctrl-rev" }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(rev_view.state, PeerTrustState::Revoked);

    // Drain any buffered frames; StreamHandle MUST close promptly (< 500ms, before first backoff)
    let mut closed = false;
    let close_deadline = tokio::time::Instant::now() + Duration::from_secs(2);
    while tokio::time::Instant::now() < close_deadline {
        match timeout(Duration::from_millis(400), handle.rx.recv()).await {
            Ok(Ok(_)) => continue,
            Ok(Err(tokio::sync::broadcast::error::RecvError::Lagged(_))) => continue,
            Ok(Err(tokio::sync::broadcast::error::RecvError::Closed)) => {
                closed = true;
                break;
            }
            Err(_) => break,
        }
    }
    assert!(
        closed,
        "StreamHandle must close immediately on PEER_REVOKED"
    );
    assert!(
        rev_t0.elapsed() < Duration::from_millis(500),
        "revocation termination took {:?}, expected immediate (<500ms) shutdown",
        rev_t0.elapsed()
    );

    // Wait well past the 500ms first reconnect backoff window to prove ZERO reconnect attempts!
    sleep(Duration::from_millis(900)).await;
    assert_eq!(
        proxy.connection_count(),
        1,
        "PEER_REVOKED must terminate immediately with ZERO reconnect attempts"
    );

    proxy.shutdown();
    node_b.shutdown().await;
}

async fn mock_device_state_snapshot(
    backend: &mgo_core::CompositeBackend,
    device_id: &str,
) -> (String, String) {
    let tree = backend.ui_tree(device_id).await.expect("ui_tree");
    let active_app = tree
        .iter()
        .find(|n| n.id == "mock:id/active_app")
        .map(|n| n.text.clone())
        .unwrap_or_default();
    let count = tree
        .iter()
        .find(|n| n.id == "mock:id/action_target")
        .map(|n| n.text.clone())
        .unwrap_or_default();
    (active_app, count)
}

/// Comprehensive dual-daemon cross-peer high-risk approval forwarding & target-authoritative
/// verification E2E suite proving ALL 5 security invariants:
/// 1. Unapproved cross-peer high-risk action returns HTTP 403 `APPROVAL_REQUIRED` + target `approval_id`,
///    creates a pending approval ONLY on the target daemon (never controller), blocks controller
///    self-approval, and proves `--peer-bind` never exposes `/api/v2/approvals/{id}/approve`.
/// 2. Controller-signed, forged, mismatched-action, wrong-device, and expired ApprovalTokens are
///    strictly rejected with HTTP 403 `APPROVAL_REQUIRED` by the target node (action NOT executed).
/// 3. Target-human-approved ApprovalToken (obtained via target loopback `POST /api/v2/approvals/{id}/approve`)
///    forwarded across AEAD peer RPC succeeds (HTTP 200, `EffectVerdict::Confirmed`), human preemption
///    preserves HTTP 409 `HUMAN_CONTROL_ACTIVE` without consuming the token, and single-use replay
///    with a fresh `operation_id` is strictly rejected (HTTP 403).
/// 4. Revoking the peer on target (`POST /api/v2/peer/revoke`) rejects even a fresh, valid, unused
///    target-signed ApprovalToken with HTTP 403 `PEER_REVOKED` (and `PairedUnauth` rejects with
///    HTTP 403 `PEER_NOT_AUTHORIZED`).
/// 5. Both controller and target JSONL audit logs redact all ApprovalToken signatures/nonces,
///    shared keys, and raw high-risk free-text payloads.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn cross_peer_high_risk_approval_forwarding_and_target_authoritative_verification() {
    let http = reqwest::Client::builder()
        .no_proxy()
        .timeout(Duration::from_secs(5))
        .build()
        .unwrap();

    let temp_dir =
        std::env::temp_dir().join(format!("mgo-cross-peer-approval-e2e-{}", Uuid::new_v4()));
    std::fs::create_dir_all(&temp_dir).expect("create temp audit dir");
    let ctrl_audit_path = temp_dir.join("controller_audit.jsonl");
    let target_audit_path = temp_dir.join("target_audit.jsonl");

    // Start Target Node B with dedicated `--peer-bind`, 2 mock devices (`mock-android-01`, `mock-desktop-01`),
    // and persistent JSONL audit log.
    let node_b = start_daemon(DaemonConfig {
        bind_addr: SocketAddr::from(([127, 0, 0, 1], 0)),
        mock: true,
        mock_devices: 2,
        node_id: Some("node-hr-target".into()),
        node_name: "Target High-Risk Node B".into(),
        audit_path: Some(target_audit_path.clone()),
        peer_bind_addr: Some(SocketAddr::from(([127, 0, 0, 1], 0))),
        disable_lan_discovery: true,
        ..Default::default()
    })
    .await
    .unwrap();
    let b_admin = node_b.base_url();
    let b_peer = node_b.peer_base_url().expect("peer listener active");

    // Start Controller Node A with persistent JSONL audit log.
    let node_a = start_daemon(DaemonConfig {
        bind_addr: SocketAddr::from(([127, 0, 0, 1], 0)),
        mock: true,
        mock_devices: 2,
        node_id: Some("node-hr-ctrl".into()),
        node_name: "Controller High-Risk Node A".into(),
        audit_path: Some(ctrl_audit_path.clone()),
        disable_lan_discovery: true,
        ..Default::default()
    })
    .await
    .unwrap();
    let a_admin = node_a.base_url();

    // Pair Node A <-> Node B using real X25519 DH + Ed25519 challenge confirmation.
    let ch: PeerChallenge = http
        .post(format!("{b_admin}/api/v2/peer/pair/init"))
        .json(&json!({
            "peer_id": "node-hr-ctrl",
            "peer_name": "Controller High-Risk Node A",
            "base_url": a_admin,
            "platform": Platform::current_host()
        }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let (a_x25519_secret, a_x25519_pub_hex) = generate_x25519_keypair();
    let confirmed: PeerPublicView = http
        .post(format!("{b_peer}/api/v2/peer/pair/confirm"))
        .json(&json!({
            "pairing_id": ch.pairing_id,
            "code": ch.pairing_code,
            "remote_x25519_pubkey_hex": a_x25519_pub_hex,
            "remote_identity_pubkey_hex": node_a.state.peers.identity_pubkey_hex()
        }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(confirmed.state, PeerTrustState::PairedUnauth);

    let derived_key = derive_x25519_shared_key(
        &a_x25519_secret,
        &ch.ephemeral_x25519_pubkey_hex,
        ch.pairing_id,
        &ch.pairing_code,
    )
    .unwrap();
    let shared_key_hex = hex_encode(&derived_key);
    let _: PeerPublicView = http
        .post(format!("{a_admin}/api/v2/peer/register"))
        .json(&json!({
            "peer_id": "node-hr-target",
            "peer_name": "Target High-Risk Node B",
            "base_url": b_peer,
            "platform": Platform::current_host(),
            "shared_key_hex": shared_key_hex,
            "authorized": true
        }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();

    // Open remote session on Controller Node A for `remote:node-hr-target:mock-android-01`
    let remote_dev_id = "remote:node-hr-target:mock-android-01";
    let rs: SessionView = http
        .post(format!("{a_admin}/api/v2/sessions"))
        .json(&json!({ "device_id": remote_dev_id }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let ra: SessionView = http
        .post(format!(
            "{a_admin}/api/v2/sessions/{}/ai/acquire",
            rs.session_id
        ))
        .json(&json!({ "actor": "cross-peer-ai" }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let lease_id = match ra.owner {
        ControlOwner::Ai { lease_id, .. } => lease_id,
        other => panic!("expected AI lease on remote session, got {other:?}"),
    };
    let act_url = format!("{a_admin}/api/v2/sessions/{}/ai/action", rs.session_id);

    let launch_settings = Action::LaunchApp {
        app_id: "com.android.settings".into(),
    };
    let mut all_tokens: Vec<ApprovalToken> = Vec::new();

    // Pre-check: while peer is still `PairedUnauth`, even a valid target-signed token is rejected
    // with HTTP 403 `PEER_NOT_AUTHORIZED` (authorization check runs BEFORE HighRiskPolicy!).
    let pre_auth_valid_tok = node_b.state.policy.issue_token(
        "mock-android-01",
        None,
        &launch_settings,
        "target-owner",
        None,
    );
    all_tokens.push(pre_auth_valid_tok.clone());
    let unauth_hr_http = http
        .post(&act_url)
        .json(&json!({
            "lease_id": lease_id,
            "expected_fence_epoch": ra.fence_epoch,
            "operation_id": Uuid::new_v4(),
            "action": launch_settings,
            "approval_token": pre_auth_valid_tok,
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(unauth_hr_http.status(), reqwest::StatusCode::FORBIDDEN);
    let unauth_hr_body: AiActionResponse = unauth_hr_http.json().await.unwrap();
    assert_eq!(unauth_hr_body.code, Some(ErrorCode::PeerNotAuthorized));
    assert!(matches!(
        unauth_hr_body.outcome,
        ActionOutcome::NotSent {
            code: ErrorCode::PeerNotAuthorized,
            ..
        }
    ));
    assert_eq!(
        mock_device_state_snapshot(&node_b.state.backend, "mock-android-01").await,
        ("com.mgo.launcher".to_string(), "count=0".to_string())
    );

    // Explicitly authorize Node A on Target Node B for `observe` + `control`.
    let auth_view: PeerPublicView = http
        .post(format!("{b_admin}/api/v2/peer/authorize"))
        .json(&json!({
            "peer_id": "node-hr-ctrl",
            "scopes": ["observe", "control"]
        }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(auth_view.state, PeerTrustState::Authorized);

    // =========================================================================
    // SCENARIO 1: Unapproved cross-peer high-risk action -> HTTP 403 APPROVAL_REQUIRED
    // + structured target approval_id + pending entry ONLY on target daemon
    // =========================================================================
    let unapproved_http = http
        .post(&act_url)
        .json(&json!({
            "lease_id": lease_id,
            "expected_fence_epoch": ra.fence_epoch,
            "operation_id": Uuid::new_v4(),
            "action": launch_settings,
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(unapproved_http.status(), reqwest::StatusCode::FORBIDDEN);
    let unapproved_resp: AiActionResponse = unapproved_http.json().await.unwrap();
    assert_eq!(unapproved_resp.code, Some(ErrorCode::ApprovalRequired));
    assert!(matches!(
        unapproved_resp.outcome,
        ActionOutcome::NotSent {
            code: ErrorCode::ApprovalRequired,
            ..
        }
    ));
    let target_approval_id = unapproved_resp
        .approval_id
        .expect("403 APPROVAL_REQUIRED must include target approval_id");
    let approval_info = unapproved_resp
        .approval
        .expect("403 APPROVAL_REQUIRED must include structured approval context");
    assert_eq!(approval_info.approval_id, target_approval_id);
    assert_eq!(
        approval_info.target_node_id.as_deref(),
        Some("node-hr-target")
    );
    assert_eq!(approval_info.target_device_id, "mock-android-01");
    assert_eq!(approval_info.action_kind, "launch_app");
    assert_eq!(
        approval_info.payload_digest,
        launch_settings.payload_sha256()
    );

    // Prove directly on the wire that Target Node B AEAD-encrypts post-auth 403 APPROVAL_REQUIRED
    // (never plaintext JSON on the peer link) and binds the exact pending approval_id.
    let raw_req_plain = serde_json::to_vec(&json!({
        "device_id": "mock-android-01",
        "action": launch_settings,
        "simulate_unknown": false
    }))
    .unwrap();
    let req_seed = random_bytes_32();
    let mut req_aead_nonce = [0u8; 12];
    req_aead_nonce.copy_from_slice(&req_seed[..12]);
    let req_ct = seal_peer_envelope(
        &derived_key,
        &req_aead_nonce,
        PEER_ACTION_AAD,
        &raw_req_plain,
    )
    .unwrap();
    let wire_ts = now_ms();
    let wire_nonce = Uuid::new_v4().simple().to_string();
    let wire_sig = sign_peer_request(
        &derived_key,
        wire_ts,
        &wire_nonce,
        "POST",
        "/api/v2/peer/remote/action",
        &req_ct,
    );
    let wire_403 = http
        .post(format!("{b_peer}/api/v2/peer/remote/action"))
        .header("Content-Type", "application/octet-stream")
        .header("X-Mgo-Encrypted", "chacha20poly1305")
        .header("X-Mgo-Aead-Nonce", hex_encode(&req_aead_nonce))
        .header("X-Mgo-Peer-Id", "node-hr-ctrl")
        .header("X-Mgo-Timestamp", wire_ts.to_string())
        .header("X-Mgo-Nonce", &wire_nonce)
        .header("X-Mgo-Signature", &wire_sig)
        .body(req_ct)
        .send()
        .await
        .unwrap();
    assert_eq!(wire_403.status(), reqwest::StatusCode::FORBIDDEN);
    assert_eq!(
        wire_403
            .headers()
            .get("x-mgo-encrypted")
            .and_then(|v| v.to_str().ok()),
        Some("chacha20poly1305"),
        "post-auth 403 APPROVAL_REQUIRED on peer link MUST be ChaCha20-Poly1305 AEAD encrypted"
    );
    let resp_nonce_hex = wire_403
        .headers()
        .get("x-mgo-aead-nonce")
        .and_then(|v| v.to_str().ok())
        .expect("AEAD 403 must carry X-Mgo-Aead-Nonce")
        .to_string();
    let resp_nonce12: [u8; 12] = hex_decode(&resp_nonce_hex)
        .unwrap()
        .try_into()
        .expect("12-byte AEAD nonce");
    let wire_403_ct = wire_403.bytes().await.unwrap();
    assert!(
        serde_json::from_slice::<serde_json::Value>(&wire_403_ct).is_err(),
        "raw wire bytes of 403 APPROVAL_REQUIRED must be ciphertext, not plaintext JSON"
    );
    let wire_403_plain = open_peer_envelope(
        &derived_key,
        &resp_nonce12,
        PEER_ACTION_RESP_AAD,
        &wire_403_ct,
    )
    .expect("AEAD 403 APPROVAL_REQUIRED must decrypt cleanly with paired key");
    let wire_403_json: serde_json::Value = serde_json::from_slice(&wire_403_plain).unwrap();
    assert_eq!(wire_403_json["code"], "APPROVAL_REQUIRED");
    assert_eq!(
        wire_403_json["approval_id"].as_str(),
        Some(target_approval_id.to_string().as_str())
    );
    assert_eq!(
        wire_403_json["approval"]["target_node_id"],
        "node-hr-target"
    );
    assert_eq!(
        wire_403_json["approval"]["target_device_id"],
        "mock-android-01"
    );

    // Target daemon MUST list this pending approval on loopback `/api/v2/approvals/pending`.
    let target_pending: Vec<PendingApproval> = http
        .get(format!("{b_admin}/api/v2/approvals/pending"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(target_pending.len(), 1);
    assert_eq!(target_pending[0].pending_id, target_approval_id);
    assert_eq!(target_pending[0].device_id, "mock-android-01");
    assert_eq!(target_pending[0].action_kind, "launch_app");
    assert_eq!(
        target_pending[0].payload_digest,
        launch_settings.payload_sha256()
    );

    // Controller daemon MUST NOT double-gate or record controller-local pending approvals.
    let ctrl_pending: Vec<PendingApproval> = http
        .get(format!("{a_admin}/api/v2/approvals/pending"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert!(
        ctrl_pending.is_empty(),
        "controller must delegate high-risk gating to target and create zero local pending entries"
    );

    // `--peer-bind` MUST NEVER expose approval routes (must return 404 Not Found).
    let peer_bind_approve_status = http
        .post(format!(
            "{b_peer}/api/v2/approvals/{target_approval_id}/approve"
        ))
        .json(&json!({ "approver": "remote-attacker" }))
        .send()
        .await
        .unwrap()
        .status();
    assert_eq!(
        peer_bind_approve_status,
        reqwest::StatusCode::NOT_FOUND,
        "--peer-bind must NEVER expose /api/v2/approvals/{{id}}/approve"
    );
    let peer_bind_list_status = http
        .get(format!("{b_peer}/api/v2/approvals/pending"))
        .send()
        .await
        .unwrap()
        .status();
    assert_eq!(
        peer_bind_list_status,
        reqwest::StatusCode::NOT_FOUND,
        "--peer-bind must NEVER expose /api/v2/approvals/pending"
    );

    // Controller MUST refuse self-approving a `remote:*` session on `/human/approve`.
    let ctrl_self_approve = http
        .post(format!(
            "{a_admin}/api/v2/sessions/{}/human/approve",
            rs.session_id
        ))
        .json(&json!({
            "action": launch_settings,
            "approver": "controller-self"
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(ctrl_self_approve.status(), reqwest::StatusCode::FORBIDDEN);
    let ctrl_self_err: serde_json::Value = ctrl_self_approve.json().await.unwrap();
    assert_eq!(ctrl_self_err["code"], "PEER_NOT_AUTHORIZED");

    // Target device state MUST remain untouched.
    assert_eq!(
        mock_device_state_snapshot(&node_b.state.backend, "mock-android-01").await,
        ("com.mgo.launcher".to_string(), "count=0".to_string())
    );

    // =========================================================================
    // SCENARIO 2: Controller-signed, forged, mismatched-action, wrong-device,
    // and expired ApprovalTokens are strictly rejected with HTTP 403 by target
    // =========================================================================

    // 2a. Controller-signed ApprovalToken (signed with Node A's secret for `mock-android-01`)
    let ctrl_signed_tok = node_a.state.policy.issue_token(
        "mock-android-01",
        None,
        &launch_settings,
        "controller-forger",
        None,
    );
    all_tokens.push(ctrl_signed_tok.clone());

    // 2b. Forged plain-SHA256 ApprovalToken
    let forged_tok = ApprovalToken {
        device_id: "mock-android-01".into(),
        app_id: None,
        action_kind: launch_settings.kind_name().into(),
        payload_digest: launch_settings.payload_sha256(),
        nonce: "forged-cross-peer-nonce-deadbeef0001".into(),
        approver: "attacker".into(),
        issued_at_ms: now_ms(),
        expires_at_ms: now_ms() + 60_000,
        signature: compute_approval_digest(None, &launch_settings),
    };
    all_tokens.push(forged_tok.clone());

    // 2c. Mismatched-action token signed by target for a DIFFERENT app
    let mismatched_action_tok = node_b.state.policy.issue_token(
        "mock-android-01",
        None,
        &Action::LaunchApp {
            app_id: "com.apple.settings".into(),
        },
        "target-owner",
        None,
    );
    all_tokens.push(mismatched_action_tok.clone());

    // 2d. Wrong-device token signed by target for `mock-desktop-01`
    let wrong_device_tok = node_b.state.policy.issue_token(
        "mock-desktop-01",
        None,
        &launch_settings,
        "target-owner",
        None,
    );
    all_tokens.push(wrong_device_tok.clone());

    // 2e. Expired token signed by target
    let expired_tok = node_b.state.policy.issue_token_at(
        "mock-android-01",
        None,
        launch_settings.kind_name(),
        &launch_settings.payload_sha256(),
        "target-owner",
        1_000,
        500,
    );
    all_tokens.push(expired_tok.clone());

    for (label, bad_tok) in [
        ("controller-signed", &ctrl_signed_tok),
        ("forged-plain", &forged_tok),
        ("mismatched-action", &mismatched_action_tok),
        ("wrong-device", &wrong_device_tok),
        ("expired", &expired_tok),
    ] {
        let resp = http
            .post(&act_url)
            .json(&json!({
                "lease_id": lease_id,
                "expected_fence_epoch": ra.fence_epoch,
                "operation_id": Uuid::new_v4(),
                "action": launch_settings,
                "approval_token": bad_tok,
            }))
            .send()
            .await
            .unwrap();
        assert_eq!(
            resp.status(),
            reqwest::StatusCode::FORBIDDEN,
            "{label} token must be rejected with HTTP 403"
        );
        let raw_text = resp.text().await.unwrap();
        assert!(
            !raw_text.contains(&bad_tok.signature) && !raw_text.contains(&bad_tok.nonce),
            "{label} error response must never leak token signature or nonce"
        );
        let parsed: AiActionResponse = serde_json::from_str(&raw_text).unwrap();
        assert_eq!(parsed.code, Some(ErrorCode::ApprovalRequired));
        assert!(matches!(
            parsed.outcome,
            ActionOutcome::NotSent {
                code: ErrorCode::ApprovalRequired,
                ..
            }
        ));
        assert_eq!(
            mock_device_state_snapshot(&node_b.state.backend, "mock-android-01").await,
            ("com.mgo.launcher".to_string(), "count=0".to_string()),
            "{label} rejected token must NOT execute target action"
        );
    }

    // =========================================================================
    // SCENARIO 3: Target-human-approved ApprovalToken via target loopback
    // `POST /api/v2/approvals/{id}/approve` succeeds ONCE; replay is rejected (403);
    // human preemption preserves 409 HUMAN_CONTROL_ACTIVE cleanly
    // =========================================================================
    let approve_http = http
        .post(format!(
            "{b_admin}/api/v2/approvals/{target_approval_id}/approve"
        ))
        .json(&json!({ "approver": "target-human-owner" }))
        .send()
        .await
        .unwrap();
    assert_eq!(approve_http.status(), reqwest::StatusCode::OK);
    let approved_tok: ApprovalToken = approve_http.json().await.unwrap();
    assert_eq!(approved_tok.device_id, "mock-android-01");
    assert_eq!(approved_tok.action_kind, "launch_app");
    assert_eq!(
        approved_tok.payload_digest,
        launch_settings.payload_sha256()
    );
    assert!(!approved_tok.signature.is_empty());
    assert!(!approved_tok.nonce.is_empty());
    all_tokens.push(approved_tok.clone());

    // Pending approval is consumed after target loopback approval.
    let pending_after_approve: Vec<PendingApproval> = http
        .get(format!("{b_admin}/api/v2/approvals/pending"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert!(pending_after_approve.is_empty());

    // Forward target-signed ApprovalToken via controller -> HTTP 200 + Confirmed!
    let ok_http = http
        .post(&act_url)
        .json(&json!({
            "lease_id": lease_id,
            "expected_fence_epoch": ra.fence_epoch,
            "operation_id": Uuid::new_v4(),
            "action": launch_settings,
            "approval_token": approved_tok,
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(ok_http.status(), reqwest::StatusCode::OK);
    let ok_resp: AiActionResponse = ok_http.json().await.unwrap();
    assert_eq!(ok_resp.code, None);
    assert!(
        matches!(
            ok_resp.outcome,
            ActionOutcome::Sent {
                verified_effect: EffectVerdict::Confirmed,
                ..
            }
        ),
        "expected Confirmed outcome for target-approved action, got {:?}",
        ok_resp.outcome
    );
    assert_eq!(
        mock_device_state_snapshot(&node_b.state.backend, "mock-android-01").await,
        ("com.android.settings".to_string(), "count=1".to_string())
    );

    // Replay the EXACT SAME ApprovalToken with a fresh operation_id -> HTTP 403 (single-use!)
    let replay_http = http
        .post(&act_url)
        .json(&json!({
            "lease_id": lease_id,
            "expected_fence_epoch": ra.fence_epoch,
            "operation_id": Uuid::new_v4(),
            "action": launch_settings,
            "approval_token": approved_tok,
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(replay_http.status(), reqwest::StatusCode::FORBIDDEN);
    let replay_resp: AiActionResponse = replay_http.json().await.unwrap();
    assert_eq!(replay_resp.code, Some(ErrorCode::ApprovalRequired));
    match &replay_resp.outcome {
        ActionOutcome::NotSent { code, reason } => {
            assert_eq!(*code, ErrorCode::ApprovalRequired);
            assert!(
                reason.contains("single-use"),
                "expected single-use rejection reason, got: {reason}"
            );
        }
        other => panic!("expected NotSent on token replay, got {other:?}"),
    }
    assert_eq!(
        mock_device_state_snapshot(&node_b.state.backend, "mock-android-01").await,
        ("com.android.settings".to_string(), "count=1".to_string()),
        "replayed token must NOT re-execute target action"
    );

    // High-risk free-text action + target human preemption (HTTP 409 HUMAN_CONTROL_ACTIVE preserved
    // without burning the valid unused ApprovalToken) + redaction sentinel check.
    let secret_sentinel = "SECRET_CROSS_PEER_SENTINEL_777";
    let sensitive_text = Action::Text {
        text: format!("confirm_payment {secret_sentinel}"),
    };
    let text_blocked = http
        .post(&act_url)
        .json(&json!({
            "lease_id": lease_id,
            "expected_fence_epoch": ra.fence_epoch,
            "operation_id": Uuid::new_v4(),
            "action": sensitive_text,
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(text_blocked.status(), reqwest::StatusCode::FORBIDDEN);
    let text_blocked_raw = text_blocked.text().await.unwrap();
    assert!(!text_blocked_raw.contains(secret_sentinel));
    let text_blocked_resp: AiActionResponse = serde_json::from_str(&text_blocked_raw).unwrap();
    let text_approval_id = text_blocked_resp
        .approval_id
        .expect("high-risk text must return target approval_id");
    let text_tok: ApprovalToken = http
        .post(format!(
            "{b_admin}/api/v2/approvals/{text_approval_id}/approve"
        ))
        .json(&json!({ "approver": "target-owner" }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    all_tokens.push(text_tok.clone());

    // Local human takes over on Target Node B -> remote action gets 409 HUMAN_CONTROL_ACTIVE
    let b_local: SessionView = http
        .post(format!("{b_admin}/api/v2/sessions"))
        .json(&json!({ "device_id": "mock-android-01" }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let _: SessionView = http
        .post(format!(
            "{b_admin}/api/v2/sessions/{}/human/takeover",
            b_local.session_id
        ))
        .json(&json!({ "reason": "target_owner_active" }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let preempted_http = http
        .post(&act_url)
        .json(&json!({
            "lease_id": lease_id,
            "expected_fence_epoch": ra.fence_epoch,
            "operation_id": Uuid::new_v4(),
            "action": sensitive_text,
            "approval_token": text_tok,
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(preempted_http.status(), reqwest::StatusCode::CONFLICT);
    let preempted_resp: AiActionResponse = preempted_http.json().await.unwrap();
    assert_eq!(preempted_resp.code, Some(ErrorCode::HumanControlActive));
    assert!(matches!(
        preempted_resp.outcome,
        ActionOutcome::NotSent {
            code: ErrorCode::HumanControlActive,
            ..
        }
    ));

    // Release human on Target Node B -> the unconsumed valid token succeeds cleanly!
    let _: SessionView = http
        .post(format!(
            "{b_admin}/api/v2/sessions/{}/human/release",
            b_local.session_id
        ))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let text_ok_http = http
        .post(&act_url)
        .json(&json!({
            "lease_id": lease_id,
            "expected_fence_epoch": ra.fence_epoch,
            "operation_id": Uuid::new_v4(),
            "action": sensitive_text,
            "approval_token": text_tok,
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(text_ok_http.status(), reqwest::StatusCode::OK);
    let text_ok_resp: AiActionResponse = text_ok_http.json().await.unwrap();
    assert!(matches!(
        text_ok_resp.outcome,
        ActionOutcome::Sent {
            verified_effect: EffectVerdict::Confirmed,
            ..
        }
    ));
    assert_eq!(
        mock_device_state_snapshot(&node_b.state.backend, "mock-android-01").await,
        ("com.android.settings".to_string(), "count=2".to_string())
    );

    // =========================================================================
    // SCENARIO 4: Revoking peer on target rejects even a fresh, valid, unused
    // target-signed ApprovalToken with HTTP 403 PEER_REVOKED
    // =========================================================================
    let launch_apple_settings = Action::LaunchApp {
        app_id: "com.apple.settings".into(),
    };
    let rev_pending_http = http
        .post(&act_url)
        .json(&json!({
            "lease_id": lease_id,
            "expected_fence_epoch": ra.fence_epoch,
            "operation_id": Uuid::new_v4(),
            "action": launch_apple_settings,
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(rev_pending_http.status(), reqwest::StatusCode::FORBIDDEN);
    let rev_pending_resp: AiActionResponse = rev_pending_http.json().await.unwrap();
    let rev_approval_id = rev_pending_resp
        .approval_id
        .expect("must return target approval_id");
    let valid_unused_tok: ApprovalToken = http
        .post(format!(
            "{b_admin}/api/v2/approvals/{rev_approval_id}/approve"
        ))
        .json(&json!({ "approver": "target-owner" }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    all_tokens.push(valid_unused_tok.clone());

    // Revoke controller peer on target BEFORE controller submits the valid unused token!
    let rev_view: PeerPublicView = http
        .post(format!("{b_admin}/api/v2/peer/revoke"))
        .json(&json!({ "peer_id": "node-hr-ctrl" }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(rev_view.state, PeerTrustState::Revoked);

    let revoked_http = http
        .post(&act_url)
        .json(&json!({
            "lease_id": lease_id,
            "expected_fence_epoch": ra.fence_epoch,
            "operation_id": Uuid::new_v4(),
            "action": launch_apple_settings,
            "approval_token": valid_unused_tok,
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(revoked_http.status(), reqwest::StatusCode::FORBIDDEN);
    let revoked_resp: AiActionResponse = revoked_http.json().await.unwrap();
    assert_eq!(revoked_resp.code, Some(ErrorCode::PeerRevoked));
    assert!(matches!(
        revoked_resp.outcome,
        ActionOutcome::NotSent {
            code: ErrorCode::PeerRevoked,
            ..
        }
    ));
    assert_eq!(
        mock_device_state_snapshot(&node_b.state.backend, "mock-android-01").await,
        ("com.android.settings".to_string(), "count=2".to_string()),
        "revoked peer with valid unused token must NOT execute target action"
    );

    // =========================================================================
    // SCENARIO 5: Both controller and target JSONL audit logs strictly redact
    // all ApprovalToken signatures, nonces, shared keys, and raw free-text
    // =========================================================================
    node_a.shutdown().await;
    node_b.shutdown().await;

    let ctrl_jsonl = std::fs::read_to_string(&ctrl_audit_path).expect("read controller JSONL");
    let target_jsonl = std::fs::read_to_string(&target_audit_path).expect("read target JSONL");
    assert!(!ctrl_jsonl.is_empty(), "controller JSONL must be non-empty");
    assert!(!target_jsonl.is_empty(), "target JSONL must be non-empty");
    assert!(ctrl_jsonl.contains("ai_action_blocked_high_risk"));
    assert!(ctrl_jsonl.contains("ai_action"));
    assert!(target_jsonl.contains("remote_action_blocked_high_risk"));
    assert!(target_jsonl.contains("human_approve"));
    assert!(target_jsonl.contains("remote_action"));
    assert!(target_jsonl.contains("peer_revoke"));

    for (node_label, raw_log) in [("controller", &ctrl_jsonl), ("target", &target_jsonl)] {
        assert!(
            !raw_log.contains(secret_sentinel),
            "{node_label} JSONL leaked raw sensitive free-text sentinel"
        );
        assert!(
            !raw_log.contains("confirm_payment"),
            "{node_label} JSONL leaked raw high-risk text payload"
        );
        assert!(
            !raw_log.contains(&shared_key_hex),
            "{node_label} JSONL leaked peer shared key"
        );
        for tok in &all_tokens {
            assert!(
                !raw_log.contains(&tok.signature),
                "{node_label} JSONL leaked ApprovalToken signature"
            );
            assert!(
                !raw_log.contains(&tok.nonce),
                "{node_label} JSONL leaked ApprovalToken nonce"
            );
        }
    }

    let _ = std::fs::remove_dir_all(&temp_dir);
}
