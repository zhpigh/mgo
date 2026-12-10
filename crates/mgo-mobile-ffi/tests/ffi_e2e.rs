use mgo_core::{PeerChallenge, Platform, RgbaFrame, SessionView, encode_rgba_to_png};
use mgo_daemon::{DaemonConfig, start_daemon};
use mgo_mobile_ffi::{
    mgo_mobile_base_url, mgo_mobile_discover_peers_json, mgo_mobile_human_takeover_json,
    mgo_mobile_pair_confirm_json, mgo_mobile_send_action_json, mgo_mobile_start, mgo_mobile_stop,
    mgo_mobile_string_free,
};
use serde_json::{Value, json};
use std::ffi::{CStr, CString, c_char};
use std::net::{SocketAddr, UdpSocket};
use std::ptr;
use std::time::Duration;
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::net::TcpListener;
use tokio::time::sleep;

unsafe fn take_c_string(ptr: *mut c_char) -> String {
    assert!(!ptr.is_null(), "expected non-null C string");
    let s = unsafe { CStr::from_ptr(ptr) }
        .to_str()
        .expect("returned C string must be valid UTF-8")
        .to_string();
    unsafe { mgo_mobile_string_free(ptr) };
    s
}

unsafe fn take_json(ptr: *mut c_char) -> Value {
    let raw = unsafe { take_c_string(ptr) };
    serde_json::from_str(&raw).unwrap_or_else(|e| panic!("invalid JSON returned ({e}): {raw}"))
}

fn cstr(s: &str) -> CString {
    CString::new(s).expect("valid C string")
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn ffi_end_to_end_start_health_discover_session_action_takeover_stop() {
    let cfg = cstr(
        &json!({
            "bind_addr": "127.0.0.1:0",
            "mock": true,
            "mock_devices": 1,
            "node_name": "mobile-ffi-test",
            "platform": "ios"
        })
        .to_string(),
    );

    let handle = unsafe { mgo_mobile_start(cfg.as_ptr()) };
    assert!(!handle.is_null(), "mgo_mobile_start should succeed");

    let base_url = unsafe { take_c_string(mgo_mobile_base_url(handle)) };
    assert!(
        base_url.starts_with("http://127.0.0.1:"),
        "expected loopback URL, got {base_url}"
    );

    // 1. Health check over loopback HTTP
    let http = reqwest::Client::builder()
        .no_proxy()
        .timeout(Duration::from_secs(5))
        .build()
        .unwrap();
    let health: Value = http
        .get(format!("{base_url}/api/v2/health"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(health["status"], "ok");
    assert_eq!(health["node"]["platform"], "ios");

    // 2. Discover peers & devices via FFI
    let disc = unsafe { take_json(mgo_mobile_discover_peers_json(handle)) };
    assert_eq!(disc["ok"], true);
    let devices = disc["devices"].as_array().unwrap();
    assert_eq!(devices.len(), 1);
    let device_id = devices[0]["id"].as_str().unwrap().to_string();

    // 3. Open session on loopback daemon
    let session: SessionView = http
        .post(format!("{base_url}/api/v2/sessions"))
        .json(&json!({ "device_id": device_id }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let sid_c = cstr(&session.session_id.to_string());

    // 4. Shorthand AI action without active lease must fail closed (`LEASE_REQUIRED`)
    let tap_c = cstr(&json!({ "kind": "tap", "x": 120, "y": 240 }).to_string());
    let no_lease = unsafe {
        take_json(mgo_mobile_send_action_json(
            handle,
            sid_c.as_ptr(),
            tap_c.as_ptr(),
        ))
    };
    assert_eq!(no_lease["ok"], false);
    assert_eq!(no_lease["code"], "LEASE_REQUIRED");

    // 5. Acquire AI lease and send action via FFI
    let leased: SessionView = http
        .post(format!(
            "{base_url}/api/v2/sessions/{}/ai/acquire",
            session.session_id
        ))
        .json(&json!({ "actor": "mobile-ai-test" }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(leased.fence_epoch, 2);

    let act_resp = unsafe {
        take_json(mgo_mobile_send_action_json(
            handle,
            sid_c.as_ptr(),
            tap_c.as_ptr(),
        ))
    };
    assert_eq!(act_resp["ok"], true, "action failed: {act_resp}");
    assert_eq!(act_resp["response"]["outcome"]["status"], "sent");
    assert_eq!(
        act_resp["response"]["outcome"]["verified_effect"],
        "confirmed"
    );

    // 6. Trigger 0ms human takeover via FFI
    let takeover = unsafe { take_json(mgo_mobile_human_takeover_json(handle, sid_c.as_ptr())) };
    assert_eq!(takeover["ok"], true);
    assert_eq!(takeover["session"]["owner"]["kind"], "human");
    assert!(takeover["session"]["fence_epoch"].as_u64().unwrap() > leased.fence_epoch);

    // 7. Subsequent AI action is blocked in 0ms (`HUMAN_CONTROL_ACTIVE`)
    let blocked = unsafe {
        take_json(mgo_mobile_send_action_json(
            handle,
            sid_c.as_ptr(),
            tap_c.as_ptr(),
        ))
    };
    assert_eq!(blocked["ok"], false);
    assert_eq!(blocked["code"], "HUMAN_CONTROL_ACTIVE");

    // 8. Human input injection via FFI succeeds
    let human_evt = cstr(&json!({ "type": "pointer_down", "x": 80, "y": 140 }).to_string());
    let hi_resp = unsafe {
        take_json(mgo_mobile_send_action_json(
            handle,
            sid_c.as_ptr(),
            human_evt.as_ptr(),
        ))
    };
    assert_eq!(hi_resp["ok"], true);

    // 9. Graceful stop frees daemon & closes listener
    unsafe { mgo_mobile_stop(handle) };
    let after_stop = http.get(format!("{base_url}/api/v2/health")).send().await;
    assert!(
        after_stop.is_err(),
        "daemon should be stopped after mgo_mobile_stop"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn ffi_lan_discovery_and_x25519_pair_confirm_end_to_end() {
    let http = reqwest::Client::builder()
        .no_proxy()
        .timeout(Duration::from_secs(5))
        .build()
        .unwrap();

    let udp_mobile = UdpSocket::bind("127.0.0.1:0")
        .unwrap()
        .local_addr()
        .unwrap();
    let udp_remote = UdpSocket::bind("127.0.0.1:0")
        .unwrap()
        .local_addr()
        .unwrap();

    // Start remote desktop daemon (Node B) with peer listener
    let node_b = start_daemon(DaemonConfig {
        bind_addr: SocketAddr::from(([127, 0, 0, 1], 0)),
        mock: true,
        mock_devices: 1,
        node_id: Some("desktop-peer-b".into()),
        node_name: "Mac Studio Peer".into(),
        peer_bind_addr: Some(SocketAddr::from(([127, 0, 0, 1], 0))),
        disable_lan_discovery: true,
        ..Default::default()
    })
    .await
    .unwrap();
    let b_admin = node_b.base_url();
    let b_peer = node_b.peer_base_url().unwrap();

    // Start mobile FFI engine with loopback UDP discovery
    let cfg = cstr(
        &json!({
            "bind_addr": "127.0.0.1:0",
            "mock": true,
            "mock_devices": 0,
            "node_id": "mobile-iphone-a",
            "node_name": "iPhone 16 Pro",
            "platform": "ios",
            "lan_bind_addr": udp_mobile.to_string(),
            "lan_target_addr": udp_remote.to_string(),
            "lan_advertise_peer_addr": "http://127.0.0.1:0"
        })
        .to_string(),
    );
    let handle = unsafe { mgo_mobile_start(cfg.as_ptr()) };
    assert!(!handle.is_null());

    // Broadcast a real Ed25519-signed NodeBeacon from Node B to the mobile engine
    let beacon = node_b.state.peers.sign_beacon(
        "desktop-peer-b",
        "Mac Studio Peer",
        Platform::Macos,
        b_peer.clone(),
    );
    let sender = tokio::net::UdpSocket::bind(udp_remote).await.unwrap();
    sender
        .send_to(&serde_json::to_vec(&beacon).unwrap(), udp_mobile)
        .await
        .unwrap();

    // Poll discover_peers_json via FFI until Node B is discovered
    let mut found_peer = false;
    for _ in 0..30 {
        let disc = unsafe { take_json(mgo_mobile_discover_peers_json(handle)) };
        if let Some(arr) = disc["discovered_peers"].as_array()
            && arr.iter().any(|p| p["node_id"] == "desktop-peer-b")
        {
            found_peer = true;
            break;
        }
        sleep(Duration::from_millis(25)).await;
    }
    assert!(
        found_peer,
        "mobile FFI engine should discover signed LAN peer beacon"
    );

    // Initiate 6-digit mutual-consent pairing on Node B
    let ch: PeerChallenge = http
        .post(format!("{b_admin}/api/v2/peer/pair/init"))
        .json(&json!({
            "peer_id": "mobile-iphone-a",
            "peer_name": "iPhone 16 Pro",
            "base_url": "http://127.0.0.1:0",
            "platform": "ios"
        }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();

    // Confirm pairing from mobile FFI via X25519 DH + Ed25519 identity binding
    let b_peer_c = cstr(&b_peer);
    let confirm_payload = cstr(
        &json!({
            "pairing_id": ch.pairing_id,
            "code": ch.pairing_code,
            "ephemeral_x25519_pubkey_hex": ch.ephemeral_x25519_pubkey_hex,
            "peer_id": "desktop-peer-b",
            "peer_name": "Mac Studio Peer",
            "platform": "macos",
            "authorize_local": true
        })
        .to_string(),
    );
    let pair_resp = unsafe {
        take_json(mgo_mobile_pair_confirm_json(
            handle,
            b_peer_c.as_ptr(),
            confirm_payload.as_ptr(),
        ))
    };
    assert_eq!(pair_resp["ok"], true, "pair_confirm failed: {pair_resp}");
    assert_eq!(pair_resp["remote_peer"]["state"], "paired_unauth");
    assert_eq!(pair_resp["local_registered"], true);

    // Authorize mobile node on Node B (`pairing != authorization`)
    let auth_resp = http
        .post(format!("{b_admin}/api/v2/peer/authorize"))
        .json(&json!({ "peer_id": "mobile-iphone-a", "scopes": ["observe", "control"] }))
        .send()
        .await
        .unwrap();
    assert!(auth_resp.status().is_success());

    // Mobile FFI discover now exposes Node B's remote device over AEAD RemotePeerBackend
    let disc_after = unsafe { take_json(mgo_mobile_discover_peers_json(handle)) };
    let devices = disc_after["devices"].as_array().unwrap();
    assert!(
        devices
            .iter()
            .any(|d| d["id"] == "remote:desktop-peer-b:mock-android-01"),
        "expected remote paired device in FFI discover output: {disc_after}"
    );

    unsafe { mgo_mobile_stop(handle) };
    node_b.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn ffi_mobile_self_android_loopback_bridge_end_to_end() {
    use base64::Engine as _;

    // Spin up an in-process synthetic loopback JSON-line server matching MgoSelfBridgeService
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let bridge_addr = listener.local_addr().unwrap();
    let bridge_task = tokio::spawn(async move {
        let mut frame_toggle = false;
        while let Ok((mut stream, _)) = listener.accept().await {
            let mut reader = BufReader::new(&mut stream);
            let mut line = String::new();
            if reader.read_line(&mut line).await.unwrap_or(0) == 0 {
                continue;
            }
            let req: Value = serde_json::from_str(&line).unwrap_or(Value::Null);
            let resp = match req["op"].as_str().unwrap_or("") {
                "health" => json!({
                    "ok": true,
                    "bridge": "android-test-bridge",
                    "version": "2.0",
                    "width": 16,
                    "height": 16,
                    "human_active": false
                }),
                "screenshot" => {
                    let color = if frame_toggle { 200u8 } else { 40u8 };
                    let rgba = RgbaFrame {
                        width: 16,
                        height: 16,
                        captured_at_ms: mgo_core::now_ms(),
                        rgba: vec![color; 16 * 16 * 4],
                    };
                    let png = encode_rgba_to_png(&rgba).unwrap();
                    let b64 = base64::engine::general_purpose::STANDARD.encode(png);
                    json!({
                        "ok": true,
                        "width": 16,
                        "height": 16,
                        "captured_at_ms": rgba.captured_at_ms,
                        "png_base64": b64
                    })
                }
                "action" => {
                    frame_toggle = !frame_toggle;
                    json!({ "ok": true, "detail": "tap_dispatched" })
                }
                "human_input" => json!({ "ok": true, "detail": "human_preemption_active" }),
                _ => json!({ "ok": false, "code": "INVALID_INPUT", "error": "unknown op" }),
            };
            let out = format!("{resp}\n");
            let _ = stream.write_all(out.as_bytes()).await;
        }
    });

    let cfg = cstr(
        &json!({
            "bind_addr": "127.0.0.1:0",
            "mock": false,
            "node_name": "android-self-test",
            "platform": "android",
            "android_self_addr": bridge_addr.to_string()
        })
        .to_string(),
    );
    let handle = unsafe { mgo_mobile_start(cfg.as_ptr()) };
    assert!(!handle.is_null());

    let disc = unsafe { take_json(mgo_mobile_discover_peers_json(handle)) };
    assert_eq!(disc["ok"], true);
    let devs = disc["devices"].as_array().unwrap();
    let self_dev = devs
        .iter()
        .find(|d| d["id"] == "mobile-self:android")
        .expect("mobile-self:android device must be discovered");
    assert_eq!(self_dev["state"], "ready");

    let base_url = unsafe { take_c_string(mgo_mobile_base_url(handle)) };
    let http = reqwest::Client::builder().no_proxy().build().unwrap();
    let session: SessionView = http
        .post(format!("{base_url}/api/v2/sessions"))
        .json(&json!({ "device_id": "mobile-self:android" }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let _leased: SessionView = http
        .post(format!(
            "{base_url}/api/v2/sessions/{}/ai/acquire",
            session.session_id
        ))
        .json(&json!({ "actor": "android-self-ai" }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();

    let sid_c = cstr(&session.session_id.to_string());
    let tap_c = cstr(&json!({ "kind": "tap", "x": 8, "y": 8 }).to_string());
    let resp = unsafe {
        take_json(mgo_mobile_send_action_json(
            handle,
            sid_c.as_ptr(),
            tap_c.as_ptr(),
        ))
    };
    assert_eq!(resp["ok"], true, "mobile-self action failed: {resp}");
    assert_eq!(resp["response"]["outcome"]["status"], "sent");

    unsafe { mgo_mobile_stop(handle) };
    bridge_task.abort();
}

#[test]
fn ffi_negative_null_pointers_invalid_utf8_and_non_loopback() {
    // Safe no-ops on null
    unsafe {
        mgo_mobile_stop(ptr::null_mut());
        mgo_mobile_string_free(ptr::null_mut());
        assert!(mgo_mobile_base_url(ptr::null()).is_null());
    }

    // Null handle returns structured INVALID_INPUT JSON
    let disc_null = unsafe { take_json(mgo_mobile_discover_peers_json(ptr::null())) };
    assert_eq!(disc_null["ok"], false);
    assert_eq!(disc_null["code"], "INVALID_INPUT");

    let valid_url = cstr("http://127.0.0.1:17321");
    let valid_code = cstr("123456");
    let valid_sid = cstr("00000000-0000-0000-0000-000000000000");
    let valid_act = cstr(r#"{"kind":"home"}"#);

    let pair_null = unsafe {
        take_json(mgo_mobile_pair_confirm_json(
            ptr::null(),
            valid_url.as_ptr(),
            valid_code.as_ptr(),
        ))
    };
    assert_eq!(pair_null["code"], "INVALID_INPUT");

    let act_null = unsafe {
        take_json(mgo_mobile_send_action_json(
            ptr::null(),
            valid_sid.as_ptr(),
            valid_act.as_ptr(),
        ))
    };
    assert_eq!(act_null["code"], "INVALID_INPUT");

    let take_null = unsafe {
        take_json(mgo_mobile_human_takeover_json(
            ptr::null(),
            valid_sid.as_ptr(),
        ))
    };
    assert_eq!(take_null["code"], "INVALID_INPUT");

    // Non-loopback bind_addr fails closed (returns null)
    let bad_bind = cstr(r#"{"bind_addr":"0.0.0.0:17320"}"#);
    assert!(unsafe { mgo_mobile_start(bad_bind.as_ptr()) }.is_null());

    // Malformed JSON config fails closed (returns null)
    let bad_json = cstr("{not-valid-json");
    assert!(unsafe { mgo_mobile_start(bad_json.as_ptr()) }.is_null());

    // Invalid UTF-8 config fails closed (returns null)
    let invalid_utf8: [u8; 3] = [0xff, 0xfe, 0x00];
    assert!(unsafe { mgo_mobile_start(invalid_utf8.as_ptr().cast::<c_char>()) }.is_null());

    // Start valid handle with NULL config (uses defaults)
    let handle = unsafe { mgo_mobile_start(ptr::null()) };
    assert!(
        !handle.is_null(),
        "NULL config_json should start with defaults"
    );

    // Null & invalid UTF-8 arguments on live handle fail closed cleanly
    let bad_utf8_ptr = invalid_utf8.as_ptr().cast::<c_char>();

    let r1 = unsafe {
        take_json(mgo_mobile_pair_confirm_json(
            handle,
            ptr::null(),
            valid_code.as_ptr(),
        ))
    };
    assert_eq!(r1["code"], "INVALID_INPUT");
    let r2 = unsafe {
        take_json(mgo_mobile_pair_confirm_json(
            handle,
            valid_url.as_ptr(),
            ptr::null(),
        ))
    };
    assert_eq!(r2["code"], "INVALID_INPUT");
    let r3 = unsafe {
        take_json(mgo_mobile_pair_confirm_json(
            handle,
            bad_utf8_ptr,
            valid_code.as_ptr(),
        ))
    };
    assert_eq!(r3["code"], "INVALID_INPUT");
    let r4 = unsafe {
        take_json(mgo_mobile_pair_confirm_json(
            handle,
            valid_url.as_ptr(),
            bad_utf8_ptr,
        ))
    };
    assert_eq!(r4["code"], "INVALID_INPUT");
    // Bare 6-digit code without pairing_id fails closed
    let r5 = unsafe {
        take_json(mgo_mobile_pair_confirm_json(
            handle,
            valid_url.as_ptr(),
            valid_code.as_ptr(),
        ))
    };
    assert_eq!(r5["code"], "INVALID_INPUT");

    let r6 = unsafe {
        take_json(mgo_mobile_send_action_json(
            handle,
            ptr::null(),
            valid_act.as_ptr(),
        ))
    };
    assert_eq!(r6["code"], "INVALID_INPUT");
    let r7 = unsafe {
        take_json(mgo_mobile_send_action_json(
            handle,
            valid_sid.as_ptr(),
            ptr::null(),
        ))
    };
    assert_eq!(r7["code"], "INVALID_INPUT");
    let r8 = unsafe {
        take_json(mgo_mobile_send_action_json(
            handle,
            bad_utf8_ptr,
            valid_act.as_ptr(),
        ))
    };
    assert_eq!(r8["code"], "INVALID_INPUT");
    let r9 = unsafe {
        take_json(mgo_mobile_send_action_json(
            handle,
            valid_sid.as_ptr(),
            bad_utf8_ptr,
        ))
    };
    assert_eq!(r9["code"], "INVALID_INPUT");

    let r10 = unsafe { take_json(mgo_mobile_human_takeover_json(handle, ptr::null())) };
    assert_eq!(r10["code"], "INVALID_INPUT");
    let r11 = unsafe { take_json(mgo_mobile_human_takeover_json(handle, bad_utf8_ptr)) };
    assert_eq!(r11["code"], "INVALID_INPUT");

    unsafe { mgo_mobile_stop(handle) };
}

#[test]
fn ffi_concurrent_calls_and_double_stop_are_uaf_free() {
    let cfg = cstr(r#"{"bind_addr":"127.0.0.1:0","mock":true,"mock_devices":1}"#);
    let handle = unsafe { mgo_mobile_start(cfg.as_ptr()) };
    assert!(!handle.is_null());
    let raw_addr = handle as usize;

    let mut threads = Vec::new();
    for _ in 0..4 {
        threads.push(std::thread::spawn(move || {
            let h = raw_addr as *const mgo_mobile_ffi::MgoMobileHandle;
            for _ in 0..10 {
                let u = unsafe { mgo_mobile_base_url(h) };
                if !u.is_null() {
                    unsafe { mgo_mobile_string_free(u) };
                }
                let d = unsafe { take_json(mgo_mobile_discover_peers_json(h)) };
                assert!(d.get("ok").is_some());
            }
        }));
    }

    // Stop while worker threads are actively calling FFI, then call stop a second time (double-stop).
    std::thread::sleep(Duration::from_millis(5));
    unsafe {
        mgo_mobile_stop(handle);
        mgo_mobile_stop(handle);
    }

    for t in threads {
        t.join().expect("FFI worker thread must not panic or crash");
    }

    // Post-stop calls on stale handle fail closed cleanly instead of UAF.
    assert!(unsafe { mgo_mobile_base_url(handle) }.is_null());
    let stale_disc = unsafe { take_json(mgo_mobile_discover_peers_json(handle)) };
    assert_eq!(stale_disc["ok"], false);
    assert_eq!(stale_disc["code"], "DEVICE_UNAVAILABLE");
}

#[test]
fn ffi_enable_lan_discovery_without_peer_bind_starts_peer_listener() {
    let cfg = cstr(r#"{"bind_addr":"127.0.0.1:0","mock":true,"enable_lan_discovery":true}"#);
    let handle = unsafe { mgo_mobile_start(cfg.as_ptr()) };
    assert!(!handle.is_null());

    let disc = unsafe { take_json(mgo_mobile_discover_peers_json(handle)) };
    assert_eq!(disc["ok"], true);
    let peer_url = disc["peer_base_url"]
        .as_str()
        .expect("peer_base_url should be active when enable_lan_discovery=true");
    assert!(
        peer_url.starts_with("http://0.0.0.0:"),
        "expected ephemeral LAN peer listener, got {peer_url}"
    );

    unsafe { mgo_mobile_stop(handle) };
}
