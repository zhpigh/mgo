//! Synthetic daemon for mirror tests: canned `/api/rpc` responses and a
//! loopback HTTP listener on 127.0.0.1:0. No device, file or external network.
#![allow(dead_code)]

use std::{
    io::{Read, Write},
    net::{SocketAddr, TcpListener, TcpStream},
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
    },
    thread::JoinHandle,
    time::Duration,
};

use serde_json::{Value, json};

pub fn bridge_response(grant_id: Option<&str>) -> Value {
    json!({"ok": true, "data": {"phone_bridge": {
        "bridge_token": "bridge-1", "device_id": "device-1", "session_id": "session-1",
        "claim_id": "claim-1", "claim_epoch": 4, "fence_epoch": 9, "grant_id": grant_id,
        "operation_id": "00000000-0000-0000-0000-000000000001", "idempotency_key": "idempotency-1",
        "stream_id": "stream-1", "subscription_id": "subscription-1"
    }}})
}

pub fn transform_json() -> Value {
    json!({"generation": 3, "rotation": "degrees0", "device_width": 100, "device_height": 200,
        "viewport_width": 100, "viewport_height": 200, "offset_x": 0, "offset_y": 0})
}

/// One synthetic frame; the three pixel bytes are the placeholder "mgo".
pub fn frame_response(sequence: u64, session: &str, transform: Value) -> Value {
    let key = json!({"device_id": "device-1", "session_id": session,
        "stream_id": "stream-1", "subscription_id": "subscription-1"});
    json!({"ok": true, "data": {
        "key": key,
        "token": {"key": key, "sequence": sequence, "credit_generation": 2, "byte_len": 3,
            "surface_token_id": "surface-1", "expires_at": 10000},
        "metadata": {"sequence": sequence, "capture_clock_id": "clock-1", "captured_at": sequence,
            "width": 100, "height": 200, "pixel_format": "opaque", "codec_format": "png",
            "orientation": "degrees0", "display_transform": transform, "keyframe": true,
            "discontinuity": false, "byte_len": 3,
            "evidence": {"evidence_id": format!("evidence-{sequence}"), "kind": "mock_contract",
                "source": "test", "source_version": "1", "observed_at": sequence,
                "hash": "0000000000000000000000000000000000000000000000000000000000000000",
                "interpretation": "synthetic"}},
        "pixels_base64": "bWdv"
    }})
}

pub fn input_response() -> Value {
    let result = json!({"schema_version": {"major": 1, "minor": 0},
        "operation_id": "00000000-0000-0000-0000-000000000001",
        "device_id": "device-1", "session_id": "session-1", "claim_id": "claim-1", "claim_epoch": 4,
        "fence_epoch": 9, "actor_id": "human-1", "state": "completed", "outcome": "completed",
        "was_dispatched": true, "effect_confirmation": "not_requested",
        "delivery_disposition": "delivered_unverified", "lease_invalidated": false, "error": null,
        "evidence": null, "accepted_at": 1, "dispatched_at": 1, "finished_at": 1, "reconciled_at": null});
    json!({"ok": true, "data": {"outcome": "accepted", "result": result}})
}

/// Loopback HTTP stand-in for the daemon's `/api/rpc` route.
pub struct FakeDaemon {
    pub addr: SocketAddr,
    pub requests: Arc<Mutex<Vec<Value>>>,
    stop: Arc<AtomicBool>,
    handle: Option<JoinHandle<()>>,
}

impl FakeDaemon {
    pub fn start(grant_id: Option<&'static str>) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").expect("bind loopback");
        let addr = listener.local_addr().expect("local addr");
        let requests = Arc::new(Mutex::new(Vec::new()));
        let stop = Arc::new(AtomicBool::new(false));
        let (log, halt) = (requests.clone(), stop.clone());
        let handle = std::thread::spawn(move || {
            let mut sequence = 7;
            for stream in listener.incoming() {
                if halt.load(Ordering::SeqCst) {
                    break;
                }
                let Ok(stream) = stream else { continue };
                serve(stream, grant_id, &mut sequence, &log);
            }
        });
        Self {
            addr,
            requests,
            stop,
            handle: Some(handle),
        }
    }

    pub fn ops(&self) -> Vec<String> {
        self.requests
            .lock()
            .unwrap()
            .iter()
            .map(|request| request["op"].as_str().unwrap_or("?").to_owned())
            .collect()
    }

    pub fn last(&self) -> Value {
        self.requests
            .lock()
            .unwrap()
            .last()
            .cloned()
            .unwrap_or(Value::Null)
    }
}

impl Drop for FakeDaemon {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
        let _ = TcpStream::connect(self.addr);
        if let Some(handle) = self.handle.take() {
            let _ = handle.join();
        }
    }
}

fn serve(
    mut stream: TcpStream,
    grant_id: Option<&str>,
    sequence: &mut u64,
    log: &Mutex<Vec<Value>>,
) {
    let _ = stream.set_read_timeout(Some(Duration::from_secs(5)));
    let mut raw = Vec::new();
    let _ = stream.read_to_end(&mut raw);
    let Some(split) = raw.windows(4).position(|window| window == b"\r\n\r\n") else {
        return;
    };
    let head = String::from_utf8_lossy(&raw[..split]).to_string();
    let body = &raw[split + 4..];
    assert!(
        head.starts_with("POST /api/rpc HTTP/1.1"),
        "unexpected request line"
    );
    let Ok(request) = serde_json::from_slice::<Value>(body) else {
        return;
    };
    log.lock().unwrap().push(request.clone());
    let response = match request["op"].as_str() {
        Some("bridge_open") => bridge_response(grant_id),
        Some("frame_next") => {
            let frame = frame_response(*sequence, "session-1", transform_json());
            *sequence += 1;
            frame
        }
        Some("frame_input") => input_response(),
        _ => json!({"ok": false, "data": {"error": {"code": "invalid_request"}}}),
    };
    let payload = serde_json::to_vec(&response).unwrap();
    let _ = write!(
        stream,
        "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
        payload.len()
    );
    let _ = stream.write_all(&payload);
}

/// A loopback HTTP stand-in that delays every response, standing in for a
/// daemon that is waiting for a human to be present.
///
/// This exercises the real product transport (`LoopbackRpc`), not a fake RPC
/// trait implementation, so it proves the client budget actually covers the
/// delay.
pub struct DelayedDaemon {
    pub addr: SocketAddr,
    delay: Duration,
    stop: Arc<AtomicBool>,
    handle: Option<JoinHandle<()>>,
}

impl DelayedDaemon {
    pub fn start(delay: Duration) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").expect("bind loopback");
        let addr = listener.local_addr().expect("local addr");
        let stop = Arc::new(AtomicBool::new(false));
        let (halt, wait) = (stop.clone(), delay);
        let handle = std::thread::spawn(move || {
            for stream in listener.incoming() {
                if halt.load(Ordering::SeqCst) {
                    break;
                }
                let Ok(stream) = stream else { continue };
                serve_delayed(stream, wait, &mut 7);
            }
        });
        Self {
            addr,
            delay,
            stop,
            handle: Some(handle),
        }
    }

    pub fn delay(&self) -> Duration {
        self.delay
    }
}

impl Drop for DelayedDaemon {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
        let _ = TcpStream::connect(self.addr);
        if let Some(handle) = self.handle.take() {
            let _ = handle.join();
        }
    }
}

fn serve_delayed(mut stream: TcpStream, delay: Duration, sequence: &mut u64) {
    let _ = stream.set_read_timeout(Some(Duration::from_secs(5)));
    let mut raw = Vec::new();
    let _ = stream.read_to_end(&mut raw);
    let Some(split) = raw.windows(4).position(|window| window == b"\r\n\r\n") else {
        return;
    };
    let body = &raw[split + 4..];
    let Ok(request) = serde_json::from_slice::<Value>(body) else {
        return;
    };
    // The delay stands in for the daemon waiting for a human to answer the
    // system presence prompt. Only the takeover route waits for a human;
    // every other route answers immediately, as the daemon does.
    let is_takeover = request["op"].as_str() == Some("human_takeover");
    if is_takeover {
        std::thread::sleep(delay);
    }
    let response = match request["op"].as_str() {
        Some("bridge_open") => bridge_response(Some("grant-1")),
        Some("human_takeover") => json!({"ok": true, "data": {
            "takeover": "accepted", "grant_id": "grant-2", "fence_epoch": 10,
            "scope": ["tap", "swipe", "release"]}}),
        Some("frame_next") => {
            let frame = frame_response(*sequence, "session-1", transform_json());
            *sequence += 1;
            frame
        }
        _ => json!({"ok": false, "data": {"error": {"code": "invalid_request"}}}),
    };
    let payload = serde_json::to_vec(&response).unwrap();
    let _ = write!(
        stream,
        "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
        payload.len()
    );
    let _ = stream.write_all(&payload);
}
