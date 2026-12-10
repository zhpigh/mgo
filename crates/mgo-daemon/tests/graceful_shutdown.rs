use futures_util::StreamExt;
use mgo_backends::{MockBackend, RemotePeerBackend};
use mgo_core::{AuditJournal, CompositeBackend, ControlBackend, PeerRegistry, SessionView};
use mgo_daemon::{AppState, DaemonConfig, LanDiscoveryConfig, start_daemon_with_state};
use std::net::SocketAddr;
use std::sync::Arc;
use std::time::Duration;
use tokio_tungstenite::tungstenite::Message;
use uuid::Uuid;

#[tokio::test]
async fn graceful_shutdown_drains_http_ws_streams_lan_beacon_sessions_and_audit() {
    let dir = std::env::temp_dir().join(format!("mgo-shutdown-test-{}", Uuid::new_v4()));
    let audit_path = dir.join("audit.jsonl");

    // Pick two free ephemeral loopback UDP ports for deterministic LAN discovery beacon testing.
    let probe_a = std::net::UdpSocket::bind("127.0.0.1:0").expect("bind probe udp a");
    let probe_b = std::net::UdpSocket::bind("127.0.0.1:0").expect("bind probe udp b");
    let beacon_bind = probe_a.local_addr().unwrap();
    let beacon_target = probe_b.local_addr().unwrap();
    drop(probe_a);
    drop(probe_b);

    let node_id = "node-graceful-shutdown".to_string();
    let peers = Arc::new(PeerRegistry::new());
    let mock_backend = Arc::new(MockBackend::with_device_count(&node_id, 2));
    let remote_backend = Arc::new(RemotePeerBackend::new(&node_id, Arc::clone(&peers)));
    let composite = Arc::new(CompositeBackend::new(vec![
        Arc::clone(&mock_backend) as Arc<dyn ControlBackend>,
        remote_backend as Arc<dyn ControlBackend>,
    ]));

    let cfg = DaemonConfig {
        bind_addr: SocketAddr::from(([127, 0, 0, 1], 0)),
        mock: true,
        mock_devices: 2,
        node_id: Some(node_id.clone()),
        node_name: "graceful-shutdown-test".into(),
        audit_path: Some(audit_path.clone()),
        peer_bind_addr: Some(SocketAddr::from(([127, 0, 0, 1], 0))),
        lan_discovery: Some(LanDiscoveryConfig::loopback_unicast(
            beacon_bind,
            beacon_target,
            "http://127.0.0.1:17321",
        )),
        disable_lan_discovery: false,
    };

    let state = AppState::from_config_with_parts(&cfg, node_id, peers, composite);
    let daemon = start_daemon_with_state(cfg, state.clone())
        .await
        .expect("start mock daemon with LAN beacon and peer listener");

    let base = daemon.base_url();
    let peer_base = daemon
        .peer_base_url()
        .expect("peer listener should be active");
    let http = reqwest::Client::builder()
        .no_proxy()
        .timeout(Duration::from_secs(2))
        .build()
        .unwrap();

    // Verify HTTP health endpoint is live before shutdown.
    let health = http
        .get(format!("{base}/api/v2/health"))
        .send()
        .await
        .expect("health request");
    assert!(health.status().is_success());

    // Open two active mock sessions.
    let s1: SessionView = http
        .post(format!("{base}/api/v2/sessions"))
        .json(&serde_json::json!({ "device_id": "mock-android-01" }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let s2: SessionView = http
        .post(format!("{base}/api/v2/sessions"))
        .json(&serde_json::json!({ "device_id": "mock-desktop-01" }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(state.sessions.list_sessions().len(), 2);

    // Connect a live WebSocket mirror stream for session 1 and confirm frames are flowing.
    let ws_url = format!(
        "ws://{}/ws/v2/sessions/{}/mirror",
        daemon.addr, s1.session_id
    );
    let (mut ws_stream, _) = tokio_tungstenite::connect_async(&ws_url)
        .await
        .expect("connect WS mirror");

    let mut saw_init = false;
    let mut saw_binary_frame = false;
    for _ in 0..8 {
        let msg = tokio::time::timeout(Duration::from_secs(2), ws_stream.next())
            .await
            .expect("ws recv timeout")
            .expect("ws stream open")
            .expect("ws frame ok");
        match msg {
            Message::Text(txt) if txt.contains("\"type\":\"init\"") => saw_init = true,
            Message::Binary(bin) if !bin.is_empty() => saw_binary_frame = true,
            _ => {}
        }
        if saw_init && saw_binary_frame {
            break;
        }
    }
    assert!(saw_init, "expected WS init message");
    assert!(saw_binary_frame, "expected live WS binary video frame");
    assert_eq!(state.active_mirror_streams(), 1);
    assert!(
        mock_backend.active_stream_tasks() >= 1,
        "expected active mock stream emitter task before shutdown"
    );

    // Trigger graceful shutdown while the WS client and sessions are still active.
    // Must complete promptly with zero hangs!
    let report = tokio::time::timeout(Duration::from_secs(3), daemon.shutdown_with_report())
        .await
        .expect("graceful shutdown must not hang with active WS stream");

    assert!(!report.already_shut_down);
    assert_eq!(report.sessions_closed, 2);
    assert!(
        report.streams_stopped >= 1,
        "expected at least 1 active stream stopped, got {}",
        report.streams_stopped
    );
    assert!(state.is_shutting_down());
    assert!(
        state.sessions.list_sessions().is_empty(),
        "all sessions must be closed on shutdown"
    );
    assert_eq!(
        state.active_mirror_streams(),
        0,
        "all WS mirror handlers must exit cleanly"
    );

    // Client side of the WebSocket must promptly observe graceful Close / EOF.
    let mut observed_ws_end = false;
    for _ in 0..16 {
        match tokio::time::timeout(Duration::from_secs(1), ws_stream.next()).await {
            Ok(Some(Ok(Message::Close(frame)))) => {
                if let Some(cf) = frame {
                    assert_eq!(
                        cf.code,
                        tokio_tungstenite::tungstenite::protocol::frame::coding::CloseCode::Away
                    );
                    assert_eq!(cf.reason.as_str(), "DAEMON_SHUTDOWN");
                }
                observed_ws_end = true;
                break;
            }
            Ok(None) | Ok(Some(Err(_))) => {
                observed_ws_end = true;
                break;
            }
            Ok(Some(Ok(_))) => continue,
            Err(_) => break,
        }
    }
    assert!(
        observed_ws_end,
        "WS client must observe clean close/EOF when daemon shuts down"
    );

    // Wait briefly for the spawned mock background stream emitter task to drop its guard.
    let mut leaked = mock_backend.active_stream_tasks();
    for _ in 0..50 {
        if leaked == 0 {
            break;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
        leaked = mock_backend.active_stream_tasks();
    }
    assert_eq!(
        leaked, 0,
        "zero mock stream emitter tasks may remain running after shutdown"
    );

    // Both HTTP and peer listeners must be closed cleanly.
    assert!(
        http.get(format!("{base}/api/v2/health"))
            .send()
            .await
            .is_err(),
        "main HTTP server should no longer accept connections"
    );
    assert!(
        http.get(format!("{peer_base}/api/v2/peer/remote/devices"))
            .send()
            .await
            .is_err(),
        "peer HTTP server should no longer accept connections"
    );

    // Audit JSONL on disk must contain both session_close records and daemon_shutdown cleanly flushed.
    let reloaded = AuditJournal::open_jsonl(&audit_path);
    let audit_rep = reloaded.query(None, None);
    assert!(
        audit_rep.coverage_complete,
        "audit coverage must be complete after shutdown: {:?}",
        audit_rep.gaps
    );
    let closed_ids: Vec<Uuid> = audit_rep
        .entries
        .iter()
        .filter(|e| e.event_type == "session_close" && e.outcome_summary == "daemon_shutdown")
        .filter_map(|e| e.session_id)
        .collect();
    assert!(closed_ids.contains(&s1.session_id));
    assert!(closed_ids.contains(&s2.session_id));
    let shutdown_entries = audit_rep
        .entries
        .iter()
        .filter(|e| e.event_type == "daemon_shutdown")
        .count();
    assert_eq!(shutdown_entries, 1);

    // Calling `state.shutdown()` again must be idempotent and never duplicate `daemon_shutdown`.
    let second = state.shutdown().await;
    assert!(second.already_shut_down);
    assert_eq!(second.sessions_closed, 0);
    assert_eq!(second.streams_stopped, 0);

    let _ = std::fs::remove_dir_all(&dir);
}
