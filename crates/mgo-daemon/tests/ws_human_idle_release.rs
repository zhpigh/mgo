use futures_util::{SinkExt, StreamExt};
use mgo_core::{AuditReport, ControlOwner, SessionView, WS_HUMAN_INPUT_REASON};
use mgo_daemon::{AppState, DaemonConfig, start_daemon_with_state};
use serde_json::{Value, json};
use std::net::SocketAddr;
use std::time::Duration;
use tokio::time::{Instant, sleep, timeout};
use tokio_tungstenite::tungstenite::Message as WsMsg;

async fn start_short_idle_daemon(idle_ms: u64) -> mgo_daemon::RunningDaemon {
    let cfg = DaemonConfig {
        bind_addr: SocketAddr::from(([127, 0, 0, 1], 0)),
        mock: true,
        mock_devices: 2,
        node_id: Some("node-ws-idle-test".into()),
        node_name: "ws-idle-test".into(),
        audit_path: None,
        ..Default::default()
    };
    let state = AppState::from_config(&cfg).with_ws_human_idle_release_ms(idle_ms);
    start_daemon_with_state(cfg, state)
        .await
        .expect("start mock daemon")
}

async fn next_ws_json_matching<S>(
    ws: &mut S,
    wait: Duration,
    mut predicate: impl FnMut(&Value) -> bool,
) -> Option<Value>
where
    S: futures_util::Stream<Item = Result<WsMsg, tokio_tungstenite::tungstenite::Error>> + Unpin,
{
    let deadline = Instant::now() + wait;
    while Instant::now() < deadline {
        let remaining = deadline.saturating_duration_since(Instant::now());
        match timeout(remaining, ws.next()).await {
            Ok(Some(Ok(WsMsg::Text(txt)))) => {
                if let Ok(val) = serde_json::from_str::<Value>(&txt)
                    && predicate(&val)
                {
                    return Some(val);
                }
            }
            Ok(Some(Ok(WsMsg::Binary(_)))) => continue,
            Ok(Some(Ok(WsMsg::Ping(_) | WsMsg::Pong(_)))) => continue,
            _ => break,
        }
    }
    None
}

#[tokio::test]
async fn ws_pointer_hold_suspends_idle_release_and_pointer_up_auto_releases_to_idle() {
    let daemon = start_short_idle_daemon(150).await;
    let base = daemon.base_url();
    let http = reqwest::Client::builder().no_proxy().build().unwrap();

    // Open mirror session + sibling AI session on mock-android-01.
    let mirror_sess: SessionView = http
        .post(format!("{base}/api/v2/sessions"))
        .json(&json!({ "device_id": "mock-android-01" }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let ai_sess: SessionView = http
        .post(format!("{base}/api/v2/sessions"))
        .json(&json!({ "device_id": "mock-android-01" }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();

    let ws_url = format!(
        "ws://{}/ws/v2/sessions/{}/mirror",
        daemon.addr, mirror_sess.session_id
    );
    let (mut ws, _) = tokio_tungstenite::connect_async(&ws_url).await.unwrap();
    let init = next_ws_json_matching(&mut ws, Duration::from_secs(2), |v| {
        v.get("type").and_then(Value::as_str) == Some("init")
    })
    .await
    .expect("must receive init message");
    assert_eq!(init["owner"]["kind"], "idle");

    // 1. PointerDown -> transitions immediately to Human("ws_human_input") and sends state message.
    ws.send(WsMsg::Text(
        json!({ "type": "pointer_down", "x": 120, "y": 240 })
            .to_string()
            .into(),
    ))
    .await
    .unwrap();

    let human_msg = next_ws_json_matching(&mut ws, Duration::from_secs(2), |v| {
        v.get("type").and_then(Value::as_str) == Some("state")
            && v["owner"]["kind"].as_str() == Some("human")
    })
    .await
    .expect("must receive Human state message after PointerDown");
    assert_eq!(human_msg["owner"]["reason"], WS_HUMAN_INPUT_REASON);
    let human_epoch = human_msg["fence_epoch"].as_u64().unwrap();

    // 2. Holding PointerDown past 2.5x idle timeout MUST NOT auto-release!
    let premature_idle = next_ws_json_matching(&mut ws, Duration::from_millis(380), |v| {
        v.get("type").and_then(Value::as_str) == Some("state")
            && v["owner"]["kind"].as_str() == Some("idle")
    })
    .await;
    assert!(
        premature_idle.is_none(),
        "holding PointerDown must suspend idle auto-release, got {premature_idle:?}"
    );

    // AI acquire MUST still fail with 409 HUMAN_CONTROL_ACTIVE while finger is held down.
    let blocked_resp = http
        .post(format!(
            "{base}/api/v2/sessions/{}/ai/acquire",
            ai_sess.session_id
        ))
        .json(&json!({ "actor": "ai-agent" }))
        .send()
        .await
        .unwrap();
    assert_eq!(blocked_resp.status(), reqwest::StatusCode::CONFLICT);
    let blocked_body: Value = blocked_resp.json().await.unwrap();
    assert_eq!(blocked_body["code"], "HUMAN_CONTROL_ACTIVE");

    // 3. PointerUp -> arms idle timer; after idle timeout WS automatically pushes Idle state!
    ws.send(WsMsg::Text(
        json!({ "type": "pointer_up", "x": 120, "y": 240 })
            .to_string()
            .into(),
    ))
    .await
    .unwrap();

    let idle_msg = next_ws_json_matching(&mut ws, Duration::from_secs(2), |v| {
        v.get("type").and_then(Value::as_str) == Some("state")
            && v["owner"]["kind"].as_str() == Some("idle")
    })
    .await
    .expect("WS must automatically push Idle state after PointerUp + idle timeout");
    assert!(
        idle_msg["fence_epoch"].as_u64().unwrap() > human_epoch,
        "auto-release must bump fence_epoch"
    );

    // 4. AI can now acquire lease cleanly without 409!
    let ai_ok = http
        .post(format!(
            "{base}/api/v2/sessions/{}/ai/acquire",
            ai_sess.session_id
        ))
        .json(&json!({ "actor": "ai-agent" }))
        .send()
        .await
        .unwrap();
    assert!(
        ai_ok.status().is_success(),
        "AI must acquire lease after idle auto-release, got {}",
        ai_ok.status()
    );
    let ai_view: SessionView = ai_ok.json().await.unwrap();
    assert!(matches!(ai_view.owner, ControlOwner::Ai { .. }));

    // 5. Audit journal records ws_human_idle_release.
    let audit: AuditReport = http
        .get(format!(
            "{base}/api/v2/audit?session_id={}",
            mirror_sess.session_id
        ))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert!(
        audit
            .entries
            .iter()
            .any(|e| e.event_type == "ws_human_idle_release"),
        "audit journal must record ws_human_idle_release"
    );

    let _ = ws.close(None).await;
    daemon.shutdown().await;
}

#[tokio::test]
async fn ws_text_and_key_press_auto_release_after_idle_timeout() {
    let daemon = start_short_idle_daemon(120).await;
    let base = daemon.base_url();
    let http = reqwest::Client::builder().no_proxy().build().unwrap();

    let sess: SessionView = http
        .post(format!("{base}/api/v2/sessions"))
        .json(&json!({ "device_id": "mock-android-01" }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();

    let ws_url = format!(
        "ws://{}/ws/v2/sessions/{}/mirror",
        daemon.addr, sess.session_id
    );
    let (mut ws, _) = tokio_tungstenite::connect_async(&ws_url).await.unwrap();
    let _ = next_ws_json_matching(&mut ws, Duration::from_secs(2), |v| {
        v.get("type").and_then(Value::as_str) == Some("init")
    })
    .await
    .expect("init");

    // KeyPress -> Human -> auto-release to Idle
    ws.send(WsMsg::Text(
        json!({ "type": "key_press", "key": "Enter" })
            .to_string()
            .into(),
    ))
    .await
    .unwrap();
    assert!(
        next_ws_json_matching(&mut ws, Duration::from_secs(2), |v| {
            v.get("type").and_then(Value::as_str) == Some("state")
                && v["owner"]["kind"].as_str() == Some("human")
        })
        .await
        .is_some()
    );
    assert!(
        next_ws_json_matching(&mut ws, Duration::from_secs(2), |v| {
            v.get("type").and_then(Value::as_str) == Some("state")
                && v["owner"]["kind"].as_str() == Some("idle")
        })
        .await
        .is_some(),
        "KeyPress must auto-release to Idle after idle timeout"
    );

    // Text -> Human -> auto-release to Idle
    ws.send(WsMsg::Text(
        json!({ "type": "text", "text": "hello" })
            .to_string()
            .into(),
    ))
    .await
    .unwrap();
    assert!(
        next_ws_json_matching(&mut ws, Duration::from_secs(2), |v| {
            v.get("type").and_then(Value::as_str) == Some("state")
                && v["owner"]["kind"].as_str() == Some("human")
        })
        .await
        .is_some()
    );
    assert!(
        next_ws_json_matching(&mut ws, Duration::from_secs(2), |v| {
            v.get("type").and_then(Value::as_str) == Some("state")
                && v["owner"]["kind"].as_str() == Some("idle")
        })
        .await
        .is_some(),
        "Text input over WS must auto-release to Idle after idle timeout"
    );

    let _ = ws.close(None).await;
    daemon.shutdown().await;
}

#[tokio::test]
async fn explicit_takeover_stays_latched_across_idle_timeout_ws_input_and_disconnect() {
    let daemon = start_short_idle_daemon(100).await;
    let base = daemon.base_url();
    let http = reqwest::Client::builder().no_proxy().build().unwrap();

    let sess: SessionView = http
        .post(format!("{base}/api/v2/sessions"))
        .json(&json!({ "device_id": "mock-android-01" }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let ai_sess: SessionView = http
        .post(format!("{base}/api/v2/sessions"))
        .json(&json!({ "device_id": "mock-android-01" }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();

    let ws_url = format!(
        "ws://{}/ws/v2/sessions/{}/mirror",
        daemon.addr, sess.session_id
    );
    let (mut ws, _) = tokio_tungstenite::connect_async(&ws_url).await.unwrap();
    let _ = next_ws_json_matching(&mut ws, Duration::from_secs(2), |v| {
        v.get("type").and_then(Value::as_str) == Some("init")
    })
    .await
    .expect("init");

    // Explicit POST /human/takeover -> MUST stay latched even past idle timeout!
    let taken: SessionView = http
        .post(format!(
            "{base}/api/v2/sessions/{}/human/takeover",
            sess.session_id
        ))
        .json(&json!({ "reason": "user_button" }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert!(matches!(
        taken.owner,
        ControlOwner::Human { ref reason, .. } if reason == "user_button"
    ));

    // Subsequent WS click + release MUST NOT clear the explicit takeover latch!
    ws.send(WsMsg::Text(
        json!({ "type": "pointer_down", "x": 50, "y": 50 })
            .to_string()
            .into(),
    ))
    .await
    .unwrap();
    ws.send(WsMsg::Text(
        json!({ "type": "pointer_up", "x": 50, "y": 50 })
            .to_string()
            .into(),
    ))
    .await
    .unwrap();

    let bogus_idle = next_ws_json_matching(&mut ws, Duration::from_millis(350), |v| {
        v.get("type").and_then(Value::as_str) == Some("state")
            && v["owner"]["kind"].as_str() == Some("idle")
    })
    .await;
    assert!(
        bogus_idle.is_none(),
        "explicit takeover must NEVER auto-release after idle timeout"
    );

    // Even closing the mirror WS MUST NOT release an explicit takeover!
    let _ = ws.close(None).await;
    drop(ws);
    sleep(Duration::from_millis(200)).await;

    let still_human: SessionView = http
        .get(format!("{base}/api/v2/sessions/{}", sess.session_id))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert!(matches!(
        still_human.owner,
        ControlOwner::Human { ref reason, .. } if reason == "user_button"
    ));

    let blocked = http
        .post(format!(
            "{base}/api/v2/sessions/{}/ai/acquire",
            ai_sess.session_id
        ))
        .json(&json!({ "actor": "ai-agent" }))
        .send()
        .await
        .unwrap();
    assert_eq!(blocked.status(), reqwest::StatusCode::CONFLICT);
    let blocked_body: Value = blocked.json().await.unwrap();
    assert_eq!(blocked_body["code"], "HUMAN_CONTROL_ACTIVE");

    // Explicit POST /human/release DOES release it cleanly.
    let released: SessionView = http
        .post(format!(
            "{base}/api/v2/sessions/{}/human/release",
            sess.session_id
        ))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(released.owner, ControlOwner::Idle);

    // Defense-in-depth: explicit POST /human/takeover passing "ws_human_input" is normalized so it
    // still stays latched until explicit release.
    let normalized: SessionView = http
        .post(format!(
            "{base}/api/v2/sessions/{}/human/takeover",
            sess.session_id
        ))
        .json(&json!({ "reason": WS_HUMAN_INPUT_REASON }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert!(matches!(
        normalized.owner,
        ControlOwner::Human { ref reason, .. } if reason != WS_HUMAN_INPUT_REASON
    ));

    daemon.shutdown().await;
}

#[tokio::test]
async fn multi_ws_same_device_syncs_idle_release_and_last_ws_disconnect_releases_cleanly() {
    let daemon = start_short_idle_daemon(140).await;
    let base = daemon.base_url();
    let http = reqwest::Client::builder().no_proxy().build().unwrap();

    let s1: SessionView = http
        .post(format!("{base}/api/v2/sessions"))
        .json(&json!({ "device_id": "mock-android-01" }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let s2: SessionView = http
        .post(format!("{base}/api/v2/sessions"))
        .json(&json!({ "device_id": "mock-android-01" }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let ai_sess: SessionView = http
        .post(format!("{base}/api/v2/sessions"))
        .json(&json!({ "device_id": "mock-android-01" }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();

    let (mut ws1, _) = tokio_tungstenite::connect_async(format!(
        "ws://{}/ws/v2/sessions/{}/mirror",
        daemon.addr, s1.session_id
    ))
    .await
    .unwrap();
    let (mut ws2, _) = tokio_tungstenite::connect_async(format!(
        "ws://{}/ws/v2/sessions/{}/mirror",
        daemon.addr, s2.session_id
    ))
    .await
    .unwrap();

    let _ = next_ws_json_matching(&mut ws1, Duration::from_secs(2), |v| {
        v.get("type").and_then(Value::as_str) == Some("init")
    })
    .await
    .expect("ws1 init");
    let _ = next_ws_json_matching(&mut ws2, Duration::from_secs(2), |v| {
        v.get("type").and_then(Value::as_str) == Some("init")
    })
    .await
    .expect("ws2 init");

    // 1. Click on WS1 -> BOTH WS1 and WS2 see Human, then BOTH see Idle after idle timeout!
    ws1.send(WsMsg::Text(
        json!({ "type": "pointer_down", "x": 80, "y": 100 })
            .to_string()
            .into(),
    ))
    .await
    .unwrap();
    ws1.send(WsMsg::Text(
        json!({ "type": "pointer_up", "x": 80, "y": 100 })
            .to_string()
            .into(),
    ))
    .await
    .unwrap();

    assert!(
        next_ws_json_matching(&mut ws2, Duration::from_secs(2), |v| {
            v.get("type").and_then(Value::as_str) == Some("state")
                && v["owner"]["kind"].as_str() == Some("human")
        })
        .await
        .is_some(),
        "sibling mirror WS2 must receive Human state"
    );
    assert!(
        next_ws_json_matching(&mut ws1, Duration::from_secs(2), |v| {
            v.get("type").and_then(Value::as_str) == Some("state")
                && v["owner"]["kind"].as_str() == Some("idle")
        })
        .await
        .is_some(),
        "WS1 must receive Idle auto-release state"
    );
    assert!(
        next_ws_json_matching(&mut ws2, Duration::from_secs(2), |v| {
            v.get("type").and_then(Value::as_str) == Some("state")
                && v["owner"]["kind"].as_str() == Some("idle")
        })
        .await
        .is_some(),
        "sibling mirror WS2 must ALSO receive Idle auto-release state"
    );

    // 2. Close WS2, then press PointerDown on WS1 (last mirror WS) and disconnect cleanly:
    //    even without PointerUp, disconnecting the last mirror WS releases sibling AI session!
    let _ = ws2.close(None).await;
    drop(ws2);
    sleep(Duration::from_millis(40)).await;

    ws1.send(WsMsg::Text(
        json!({ "type": "pointer_down", "x": 90, "y": 110 })
            .to_string()
            .into(),
    ))
    .await
    .unwrap();
    let _ = next_ws_json_matching(&mut ws1, Duration::from_secs(2), |v| {
        v.get("type").and_then(Value::as_str) == Some("state")
            && v["owner"]["kind"].as_str() == Some("human")
    })
    .await
    .expect("ws1 human");

    // Delete mirror session s1 + close last mirror WS (simulating closing the mirror window).
    let _ = http
        .delete(format!("{base}/api/v2/sessions/{}", s1.session_id))
        .send()
        .await;
    let _ = ws1.close(None).await;
    drop(ws1);

    let mut released_for_ai = false;
    for _ in 0..40 {
        let view: SessionView = http
            .get(format!("{base}/api/v2/sessions/{}", ai_sess.session_id))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        if view.owner == ControlOwner::Idle {
            released_for_ai = true;
            break;
        }
        sleep(Duration::from_millis(25)).await;
    }
    assert!(
        released_for_ai,
        "disconnecting last mirror WS must cleanly release transient ws_human_input on sibling AI session"
    );

    daemon.shutdown().await;
}
