use super::*;
use serde_json::{Value, json};
use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};

#[test]
fn authenticated_child() {
    if env::var_os(CHILD).is_some() {
        let serial = if case("wrong-serial") {
            "OTHER"
        } else {
            "FIXTURE"
        };
        let _ = serve(
            serial,
            if case("wrong-id") { 8 } else { 7 },
            None,
            None,
            None,
            env::var("MGO_UNIT_HTTP_ADDR").ok().as_deref(),
        );
    }
}
fn rpc(s: &mut UnixStream, v: &Value) -> Value {
    writeln!(s, "{v}").unwrap();
    let mut buf = String::new();
    BufReader::new(&*s).read_line(&mut buf).unwrap();
    serde_json::from_str(&buf).unwrap()
}
fn http_rpc(addr: std::net::SocketAddr, value: &Value) -> Value {
    let body = value.to_string();
    let mut stream = TcpStream::connect(addr).unwrap();
    write!(
        stream,
        "POST /api/rpc HTTP/1.1\r\nHost: 127.0.0.1:{}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
        addr.port(),
        body.len(),
        body
    )
    .unwrap();
    let mut response = String::new();
    stream.read_to_string(&mut response).unwrap();
    serde_json::from_str(response.split_once("\r\n\r\n").unwrap().1).unwrap()
}

fn wait_http(addr: std::net::SocketAddr) {
    let deadline = Instant::now() + Duration::from_secs(4);
    while Instant::now() < deadline {
        if TcpStream::connect(addr).is_ok() {
            return;
        }
        std::thread::sleep(Duration::from_millis(5));
    }
    panic!("HTTP bridge did not bind")
}

fn wait_marker(dir: &std::path::Path, name: &str) {
    let t = Instant::now();
    while !dir.join(name).exists() {
        assert!(t.elapsed() < Duration::from_secs(4), "missing {name}");
        std::thread::sleep(Duration::from_millis(5));
    }
}
#[test]
fn fake_adb_launch_through_phone_api() {
    for (name, outcome, starts) in [
        ("ok", "delivered_unverified", 1),
        ("unknown", "outcome_unknown", 1),
        ("denied", "permission_denied", 0),
        ("no-broker", "broker_unavailable", 0),
        ("fenced", "empty", 0),
        ("takeover", "empty", 0),
        ("stop-denied", "closed", 0),
        ("after-start", "delivered_unverified", 1),
        ("after-unknown", "outcome_unknown", 1),
        ("wrong-session", "permission_denied", 0),
        ("wrong-ui-peer", "broker_unavailable", 0),
        ("no-ui", "broker_unavailable", 0),
        ("wrong-identity", "permission_denied", 0),
        ("duplicate", "delivered_unverified", 1),
        ("disconnect", "closed", 0),
        ("unauthorized", "unknown_device", 0),
        ("wrong-id", "unknown_device", 0),
        ("wrong-serial", "unknown_device", 0),
        ("multiple", "unknown_device", 0),
        ("foreign", "unknown_device", 0),
        ("wrong-package", "unknown_device", 0),
        ("invalid-package", "invalid_request", 0),
        ("forged-hh", "invalid_request", 0),
        ("v1", "protocol_version_mismatch", 0),
        ("old-fence", "stale_fence", 0),
        ("old-session", "stale_session", 0),
        ("old-claim", "stale_claim", 0),
    ] {
        let dir = env::temp_dir().join(format!("mgo-phone-{}", operation().unwrap()));
        fs::create_dir(&dir).unwrap();
        fs::set_permissions(&dir, fs::Permissions::from_mode(0o700)).unwrap();
        fs::write(dir.join(name), []).unwrap();
        let (mut s, child_socket) = UnixStream::pair().unwrap();
        s.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
        let mut child = Command::new(env::current_exe().unwrap())
            .args(["--exact", "launch_mac::tests::wire::authenticated_child"])
            .env(CHILD, name)
            .env("MGO_UNIT_LAUNCH_DIR", &dir)
            .stdin(Stdio::from(OwnedFd::from(child_socket)))
            .stdout(Stdio::null())
            .spawn()
            .unwrap();
        let device = "usb-phone-1";
        let actor = format!("local-ai-{}", std::process::id());
        let claim = json!({"api_version":"2","op":"claim_open","request": {"device_id":device,"session_id":"session-1","claim_id":"claim-1","actor_id":actor,"daemon_instance_id":"daemon-1","os_user_id":format!("uid-{}",unsafe{geteuid()}),"os_session_id":format!("sid-{}",unsafe{getsid(0)}),"transport_generation":if name=="wrong-id"{8}else{7},"fence_epoch":1,"session_generation":1,"capability_revision":1,"backend_exclusivity":{"evidence_id":"none","kind":"mock_contract","source":"fixture","source_version":"1","observed_at_ms":1,"hash":"0".repeat(64),"interpretation":"fixture"}}});
        let r = rpc(&mut s, &claim);
        assert_eq!(r["outcome"]["outcome"], "claim_opened", "{name}: {r}");
        let ss = &r["outcome"]["session"];
        let now = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_millis() as u64;
        let mut submit = json!({"api_version":if name=="v1"{"1"}else{"2"},"op":"submit_ai","request":{"device_id":device,"authority_scope":{"target_lineage_id":"phone-lineage-1","target_id":"phone-target-1","target_kind":"connected_phone","deployment_mode":"desktop_installation","control_direction":"connected_phone","device_id":device},"target_id":"phone-target-1","session_id":if name=="old-session"{"other"}else{"session-1"},"claim_id":if name=="old-claim"{"other"}else{"claim-1"},"claim_epoch":ss["claim_epoch"],"fence_epoch":if name=="old-fence"{2}else{1},"actor":{"actor_class":"ai_or_untrusted_same_user","actor_id":if name=="wrong-identity"{"other"}else{&actor}},"operation_id":operation().unwrap(),"action":{"action":"launch_app","params":{"target":{"target":"connected_phone","device_id":device,"package":match name {"wrong-package"=>"org.example.other","invalid-package"=>"bad/name",_=>"org.example.synthetic"}}}},"deadline":{"clock_id":ss["daemon_boot_id"],"millis":now+9000},"timeout_ms":10000,"preconditions":[],"postconditions":[],"held_inputs":[],"idempotency_key":"once","request_id":"req","correlation_id":"corr"}});
        if name == "forged-hh" {
            submit["request"]["credential"] = json!("HH");
        }
        let admission = rpc(&mut s, &submit);
        let actual = if let Some(code) = admission["error"]["code"].as_str() {
            code.to_owned()
        } else {
            assert_eq!(
                admission["outcome"]["admission"]["admission"], "admitted",
                "{name}: {admission}"
            );
            if name == "duplicate" {
                let duplicate = rpc(&mut s, &submit);
                assert_eq!(
                    duplicate["outcome"]["admission"]["admission"],
                    "duplicate_in_progress"
                );
            }
            if name == "fenced" {
                let f = rpc(
                    &mut s,
                    &json!({"api_version":"2","op":"emergency_fence","request":{"actor":submit["request"]["actor"],"device_id":device,"session_id":"session-1","claim_id":"claim-1","claim_epoch":ss["claim_epoch"]}}),
                );
                assert_eq!(f["outcome"]["decision"]["queued_ai_removed"], 1, "{f}");
            }
            if name == "takeover" {
                wait_marker(&dir, "removed");
                assert_eq!(fs::read_to_string(dir.join("removed")).unwrap(), "1");
            }
            if name == "stop-denied" {
                wait_marker(&dir, "stop-sent");
                assert!(child.wait().unwrap().success());
            }
            if matches!(name, "disconnect" | "stop-denied") {
                "closed".into()
            } else {
                let r = rpc(
                    &mut s,
                    &json!({"api_version":"2","op":"dispatch_next","request":{}}),
                );
                if matches!(name, "after-unknown" | "after-start") {
                    assert_eq!(fs::read_to_string(dir.join("removed")).unwrap(), "0");
                }
                if let Some(code) = r["error"]["code"].as_str() {
                    code.to_owned()
                } else if r["outcome"]["result"].is_null() {
                    "empty".into()
                } else {
                    r["outcome"]["result"]["delivery_disposition"]
                        .as_str()
                        .unwrap()
                        .into()
                }
            }
        };
        drop(s);
        assert!(child.wait().unwrap().success());
        assert_eq!(actual, outcome, "{name}");
        assert_eq!(
            fs::read_to_string(dir.join("starts"))
                .unwrap_or_default()
                .lines()
                .count(),
            starts,
            "{name}"
        );
        fs::remove_dir_all(dir).unwrap();
    }
}

#[test]
fn browser_http_bridge_reuses_authorized_session_and_rejects_unbound_input() {
    let dir = env::temp_dir().join(format!("mgo-browser-{}", operation().unwrap()));
    fs::create_dir(&dir).unwrap();
    fs::set_permissions(&dir, fs::Permissions::from_mode(0o700)).unwrap();
    let (mut socket, child_socket) = UnixStream::pair().unwrap();
    socket
        .set_read_timeout(Some(Duration::from_secs(5)))
        .unwrap();
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap();
    drop(listener);
    let mut child = Command::new(env::current_exe().unwrap())
        .args(["--exact", "launch_mac::tests::wire::authenticated_child"])
        .env(CHILD, "browser-http")
        .env("MGO_UNIT_LAUNCH_DIR", &dir)
        .env("MGO_UNIT_HTTP_ADDR", addr.to_string())
        .stdin(Stdio::from(OwnedFd::from(child_socket)))
        .stdout(Stdio::null())
        .spawn()
        .unwrap();
    let device = "usb-phone-1";
    let actor = format!("local-ai-{}", std::process::id());
    let claim = json!({"api_version":"2","op":"claim_open","request": {"device_id":device,"session_id":"session-browser","claim_id":"claim-browser","actor_id":actor,"daemon_instance_id":"daemon-1","os_user_id":format!("uid-{}",unsafe{geteuid()}),"os_session_id":format!("sid-{}",unsafe{getsid(0)}),"transport_generation":7,"fence_epoch":1,"session_generation":1,"capability_revision":1,"backend_exclusivity":{"evidence_id":"none","kind":"mock_contract","source":"fixture","source_version":"1","observed_at_ms":1,"hash":"0".repeat(64),"interpretation":"fixture"}}});
    let claimed = rpc(&mut socket, &claim);
    assert_eq!(claimed["outcome"]["outcome"], "claim_opened");
    wait_http(addr);

    let opened = http_rpc(
        addr,
        &json!({
            "op": "bridge_open",
            "request": {"device_id": device, "session_id": "session-browser"}
        }),
    );
    assert_eq!(opened["ok"], true, "{opened}");
    let bridge = &opened["data"]["phone_bridge"];
    let token = bridge["bridge_token"].as_str().unwrap();
    let binding = json!({
        "device_id": device,
        "session_id": "session-browser",
        "claim_id": "claim-browser",
        "claim_epoch": bridge["claim_epoch"],
        "fence_epoch": bridge["fence_epoch"]
    });
    let next = http_rpc(
        addr,
        &json!({
            "op": "frame_next",
            "bridge_token": token,
            "binding": binding.clone(),
            "request": {"device_id": device, "session_id": "session-browser", "stream_id": bridge["stream_id"], "subscription_id": bridge["subscription_id"]}
        }),
    );
    assert_eq!(next["ok"], true, "{next}");
    assert_eq!(next["data"]["key"]["device_id"], device);
    assert!(!next["data"]["pixels_base64"].as_str().unwrap().is_empty());
    let frame = &next["data"];
    let input = http_rpc(
        addr,
        &json!({
            "op": "frame_input",
            "bridge_token": token,
            "binding": binding,
            "request": {"device_id": device, "session_id": "session-browser", "stream_id": bridge["stream_id"], "subscription_id": bridge["subscription_id"], "operation_id": bridge["operation_id"], "idempotency_key": bridge["idempotency_key"], "frame_sequence": frame["token"]["sequence"], "credit_generation": frame["token"]["credit_generation"], "transform_generation": frame["metadata"]["display_transform"]["generation"], "action": {"action": "tap", "params": {"x": 1, "y": 1}}}
        }),
    );
    assert_eq!(input["ok"], false);
    assert_eq!(
        input["data"]["error"]["code"],
        "human_action_not_authorized"
    );
    let next_two = http_rpc(
        addr,
        &json!({
            "op": "frame_next",
            "bridge_token": token,
            "binding": binding.clone(),
            "request": {"device_id": device, "session_id": "session-browser", "stream_id": bridge["stream_id"], "subscription_id": bridge["subscription_id"]}
        }),
    );
    assert_eq!(next_two["ok"], true, "{next_two}");
    let stale_frame = http_rpc(
        addr,
        &json!({
            "op": "frame_input",
            "bridge_token": token,
            "binding": binding.clone(),
            "request": {"device_id": device, "session_id": "session-browser", "stream_id": bridge["stream_id"], "subscription_id": bridge["subscription_id"], "operation_id": bridge["operation_id"], "idempotency_key": bridge["idempotency_key"], "frame_sequence": frame["token"]["sequence"], "credit_generation": frame["token"]["credit_generation"], "transform_generation": frame["metadata"]["display_transform"]["generation"], "action": {"action": "tap", "params": {"x": 1, "y": 1}}}
        }),
    );
    assert_eq!(stale_frame["data"]["error"]["code"], "stale_session");
    let stale = http_rpc(
        addr,
        &json!({
            "op": "frame_next",
            "bridge_token": token,
            "binding": {"device_id": device, "session_id": "other", "claim_id": "claim-browser", "claim_epoch": 1, "fence_epoch": 1},
            "request": {"device_id": device, "session_id": "session-browser", "stream_id": bridge["stream_id"], "subscription_id": bridge["subscription_id"]}
        }),
    );
    assert_eq!(stale["data"]["error"]["code"], "stale_fence");
    assert!(
        !dir.join("starts").exists(),
        "browser input must not launch or write"
    );
    drop(socket);
    assert!(child.wait().unwrap().success());
    fs::remove_dir_all(dir).unwrap();
}

/// Service lifetime is not the AI launch window: past it (shortened to 300 ms
/// under test) the HTTP bridge keeps serving frames, unbound input is still
/// refused and a new AI launch is refused with `deadline_exceeded`.
#[test]
fn service_outlives_launch_window_but_ai_launch_and_unbound_input_stay_refused() {
    let dir = env::temp_dir().join(format!("mgo-window-{}", operation().unwrap()));
    fs::create_dir(&dir).unwrap();
    fs::set_permissions(&dir, fs::Permissions::from_mode(0o700)).unwrap();
    let (mut socket, child_socket) = UnixStream::pair().unwrap();
    socket
        .set_read_timeout(Some(Duration::from_secs(5)))
        .unwrap();
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap();
    drop(listener);
    let mut child = Command::new(env::current_exe().unwrap())
        .args(["--exact", "launch_mac::tests::wire::authenticated_child"])
        .env(CHILD, "short-window")
        .env("MGO_UNIT_LAUNCH_DIR", &dir)
        .env("MGO_UNIT_HTTP_ADDR", addr.to_string())
        .stdin(Stdio::from(OwnedFd::from(child_socket)))
        .stdout(Stdio::null())
        .spawn()
        .unwrap();
    let device = "usb-phone-1";
    let actor = format!("local-ai-{}", std::process::id());
    let claim = json!({"api_version":"2","op":"claim_open","request": {"device_id":device,"session_id":"session-window","claim_id":"claim-window","actor_id":actor,"daemon_instance_id":"daemon-1","os_user_id":format!("uid-{}",unsafe{geteuid()}),"os_session_id":format!("sid-{}",unsafe{getsid(0)}),"transport_generation":7,"fence_epoch":1,"session_generation":1,"capability_revision":1,"backend_exclusivity":{"evidence_id":"none","kind":"mock_contract","source":"fixture","source_version":"1","observed_at_ms":1,"hash":"0".repeat(64),"interpretation":"fixture"}}});
    let claimed = rpc(&mut socket, &claim);
    assert_eq!(claimed["outcome"]["outcome"], "claim_opened", "{claimed}");
    let ss = claimed["outcome"]["session"].clone();
    wait_http(addr);
    let opened = http_rpc(
        addr,
        &json!({"op": "bridge_open", "request": {"device_id": device, "session_id": "session-window"}}),
    );
    assert_eq!(opened["ok"], true, "{opened}");
    let bridge = &opened["data"]["phone_bridge"];
    let token = bridge["bridge_token"].as_str().unwrap();
    let binding = json!({"device_id": device, "session_id": "session-window", "claim_id": "claim-window", "claim_epoch": bridge["claim_epoch"], "fence_epoch": bridge["fence_epoch"]});
    let frame_next = json!({"op": "frame_next", "bridge_token": token, "binding": binding.clone(), "request": {"device_id": device, "session_id": "session-window", "stream_id": bridge["stream_id"], "subscription_id": bridge["subscription_id"]}});

    // Outlive the shortened launch window several times over.
    std::thread::sleep(Duration::from_millis(900));
    assert!(
        child.try_wait().unwrap().is_none(),
        "service exited with the launch window"
    );
    let mut last = 0;
    let mut frame = Value::Null;
    for _ in 0..3 {
        let next = http_rpc(addr, &frame_next);
        assert_eq!(next["ok"], true, "{next}");
        let sequence = next["data"]["token"]["sequence"].as_u64().unwrap();
        assert!(
            sequence > last,
            "frame sequence must increase: {sequence} after {last}"
        );
        last = sequence;
        frame = next["data"].clone();
    }
    let input = http_rpc(
        addr,
        &json!({"op": "frame_input", "bridge_token": token, "binding": binding, "request": {"device_id": device, "session_id": "session-window", "stream_id": bridge["stream_id"], "subscription_id": bridge["subscription_id"], "operation_id": bridge["operation_id"], "idempotency_key": bridge["idempotency_key"], "frame_sequence": frame["token"]["sequence"], "credit_generation": frame["token"]["credit_generation"], "transform_generation": frame["metadata"]["display_transform"]["generation"], "action": {"action": "tap", "params": {"x": 1, "y": 1}}}}),
    );
    assert_eq!(input["ok"], false, "{input}");
    assert_eq!(
        input["data"]["error"]["code"], "human_action_not_authorized",
        "{input}"
    );
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_millis() as u64;
    let submit = json!({"api_version":"2","op":"submit_ai","request":{"device_id":device,"authority_scope":{"target_lineage_id":"phone-lineage-1","target_id":"phone-target-1","target_kind":"connected_phone","deployment_mode":"desktop_installation","control_direction":"connected_phone","device_id":device},"target_id":"phone-target-1","session_id":"session-window","claim_id":"claim-window","claim_epoch":ss["claim_epoch"],"fence_epoch":1,"actor":{"actor_class":"ai_or_untrusted_same_user","actor_id":&actor},"operation_id":operation().unwrap(),"action":{"action":"launch_app","params":{"target":{"target":"connected_phone","device_id":device,"package":"org.example.synthetic"}}},"deadline":{"clock_id":ss["daemon_boot_id"],"millis":now+9000},"timeout_ms":10000,"preconditions":[],"postconditions":[],"held_inputs":[],"idempotency_key":"once","request_id":"req","correlation_id":"corr"}});
    let refused = rpc(&mut socket, &submit);
    assert_eq!(refused["error"]["code"], "deadline_exceeded", "{refused}");
    assert!(
        child.try_wait().unwrap().is_none(),
        "a refused launch must not end the service"
    );
    assert!(!dir.join("starts").exists(), "no launch after the window");
    drop(socket);
    assert!(child.wait().unwrap().success());
    fs::remove_dir_all(dir).unwrap();
}

#[test]
fn browser_takeover_issues_limited_grant_and_rebinds_human_input() {
    let dir = env::temp_dir().join(format!("mgo-takeover-{}", operation().unwrap()));
    fs::create_dir(&dir).unwrap();
    fs::set_permissions(&dir, fs::Permissions::from_mode(0o700)).unwrap();
    let (mut socket, child_socket) = UnixStream::pair().unwrap();
    socket
        .set_read_timeout(Some(Duration::from_secs(5)))
        .unwrap();
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap();
    drop(listener);
    let mut child = Command::new(env::current_exe().unwrap())
        .args(["--exact", "launch_mac::tests::wire::authenticated_child"])
        .env(CHILD, "browser-takeover")
        .env("MGO_UNIT_LAUNCH_DIR", &dir)
        .env("MGO_UNIT_HTTP_ADDR", addr.to_string())
        .stdin(Stdio::from(OwnedFd::from(child_socket)))
        .stdout(Stdio::null())
        .spawn()
        .unwrap();
    let device = "usb-phone-1";
    let actor = format!("local-ai-{}", std::process::id());
    let session = "session-takeover";
    let claim_id = "claim-takeover";
    let claim = json!({"api_version":"2","op":"claim_open","request":{"device_id":device,"session_id":session,"claim_id":claim_id,"actor_id":actor,"daemon_instance_id":"daemon-1","os_user_id":format!("uid-{}",unsafe{geteuid()}),"os_session_id":format!("sid-{}",unsafe{getsid(0)}),"transport_generation":7,"fence_epoch":1,"session_generation":1,"capability_revision":1,"backend_exclusivity":{"evidence_id":"none","kind":"mock_contract","source":"fixture","source_version":"1","observed_at_ms":1,"hash":"0".repeat(64),"interpretation":"fixture"}}});
    let claimed = rpc(&mut socket, &claim);
    assert_eq!(claimed["outcome"]["outcome"], "claim_opened", "{claimed}");
    let ss = claimed["outcome"]["session"].clone();
    wait_http(addr);
    let opened = http_rpc(
        addr,
        &json!({"op":"bridge_open","request":{"device_id":device,"session_id":session}}),
    );
    assert_eq!(opened["ok"], true, "{opened}");
    let old_bridge = opened["data"]["phone_bridge"].clone();
    let old_binding = json!({"device_id":device,"session_id":session,"claim_id":claim_id,"claim_epoch":old_bridge["claim_epoch"],"fence_epoch":old_bridge["fence_epoch"]});
    let malformed = http_rpc(
        addr,
        &json!({"op":"human_takeover","request":{"device_id":device,"session_id":session,"extra":true}}),
    );
    assert_eq!(
        malformed["data"]["error"]["code"], "invalid_request",
        "{malformed}"
    );
    let takeover = http_rpc(
        addr,
        &json!({"op":"human_takeover","request":{"device_id":device,"session_id":session}}),
    );
    assert_eq!(takeover["ok"], true, "{takeover}");
    assert_eq!(takeover["data"]["takeover"], "accepted");
    assert_eq!(
        takeover["data"]["scope"],
        json!(["tap", "swipe", "release"])
    );
    assert!(takeover["data"]["grant_id"].as_str().is_some());

    let stale = http_rpc(
        addr,
        &json!({"op":"frame_next","bridge_token":old_bridge["bridge_token"],"binding":old_binding,"request":{"device_id":device,"session_id":session,"stream_id":old_bridge["stream_id"],"subscription_id":old_bridge["subscription_id"]}}),
    );
    assert_eq!(stale["data"]["error"]["code"], "stale_session", "{stale}");
    let opened = http_rpc(
        addr,
        &json!({"op":"bridge_open","request":{"device_id":device,"session_id":session}}),
    );
    let bridge = opened["data"]["phone_bridge"].clone();
    assert!(bridge["grant_id"].as_str().is_some());
    let binding = json!({"device_id":device,"session_id":session,"claim_id":claim_id,"claim_epoch":bridge["claim_epoch"],"fence_epoch":bridge["fence_epoch"]});
    let next = http_rpc(
        addr,
        &json!({"op":"frame_next","bridge_token":bridge["bridge_token"],"binding":binding.clone(),"request":{"device_id":device,"session_id":session,"stream_id":bridge["stream_id"],"subscription_id":bridge["subscription_id"]}}),
    );
    assert_eq!(next["ok"], true, "{next}");
    let frame = next["data"].clone();
    let input = http_rpc(
        addr,
        &json!({"op":"frame_input","bridge_token":bridge["bridge_token"],"binding":binding,"request":{"device_id":device,"session_id":session,"stream_id":bridge["stream_id"],"subscription_id":bridge["subscription_id"],"operation_id":bridge["operation_id"],"idempotency_key":bridge["idempotency_key"],"frame_sequence":frame["token"]["sequence"],"credit_generation":frame["token"]["credit_generation"],"transform_generation":frame["metadata"]["display_transform"]["generation"],"action":{"action":"tap","params":{"x":1,"y":1}}}}),
    );
    assert_eq!(input["ok"], true, "{input}");
    assert_eq!(
        fs::read_to_string(dir.join("inputs")).unwrap(),
        "input tap 1 1\n"
    );

    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_millis() as u64;
    // The AI must be refused even when it presents the current fence, so the
    // refusal proves grant exclusivity rather than a stale fence.
    let submit = json!({"api_version":"2","op":"submit_ai","request":{"device_id":device,"authority_scope":{"target_lineage_id":"phone-lineage-1","target_id":"phone-target-1","target_kind":"connected_phone","deployment_mode":"desktop_installation","control_direction":"connected_phone","device_id":device},"target_id":"phone-target-1","session_id":session,"claim_id":claim_id,"claim_epoch":ss["claim_epoch"],"fence_epoch":takeover["data"]["fence_epoch"],"actor":{"actor_class":"ai_or_untrusted_same_user","actor_id":&actor},"operation_id":operation().unwrap(),"action":{"action":"launch_app","params":{"target":{"target":"connected_phone","device_id":device,"package":"org.example.synthetic"}}},"deadline":{"clock_id":ss["daemon_boot_id"],"millis":now+9000},"timeout_ms":10000,"preconditions":[],"postconditions":[],"held_inputs":[],"idempotency_key":"ai-after-takeover","request_id":"req","correlation_id":"corr"}});
    let refused = rpc(&mut socket, &submit);
    assert_eq!(
        refused["error"]["code"], "human_action_not_authorized",
        "{refused}"
    );
    let dispatched = rpc(
        &mut socket,
        &json!({"api_version":"2","op":"dispatch_next","request":{}}),
    );
    assert_eq!(dispatched["outcome"]["result"], Value::Null, "{dispatched}");
    assert!(
        !dir.join("starts").exists(),
        "takeover path must not launch AI"
    );
    drop(socket);
    assert!(child.wait().unwrap().success());
    fs::remove_dir_all(dir).unwrap();
}
