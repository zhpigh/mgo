//! Regression coverage for the browser-console HTTP surface.
//!
//! These tests drive the real loopback server over TCP rather than the private
//! request parsers, so they would fail if the `--http` surface were dropped
//! again. The binary-level tests assert the safety property that a
//! non-loopback bind is refused before any socket is opened.

use mgo_backend_android::{MockAndroidBackend, MockFailure};
use mgo_core::Controller;
use std::{
    io::{Read, Write},
    net::{SocketAddr, TcpListener, TcpStream},
    process::Command,
    sync::Arc,
    thread,
    time::Duration,
};

const INDEX_HTML: &str = include_str!("../../../apps/mgo-desktop/index.html");

fn core() -> Controller {
    Controller::new(Some(Arc::new(MockAndroidBackend::new(
        MockFailure::None,
        Duration::ZERO,
    ))))
}

/// Bind an ephemeral loopback port, serve it on a background thread, and hand
/// back the address the kernel assigned.
fn start_http() -> SocketAddr {
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind ephemeral loopback port");
    let addr = listener
        .local_addr()
        .expect("read ephemeral loopback address");
    let core = core();
    thread::spawn(move || mgo_daemon::http::serve(listener, core));
    addr
}

/// Send one raw HTTP request and read the whole response. The server replies
/// with `Connection: close`, so reading to EOF terminates cleanly.
fn round_trip(addr: SocketAddr, request: &str) -> String {
    let mut stream = TcpStream::connect(addr).expect("connect to console");
    stream
        .set_read_timeout(Some(Duration::from_secs(5)))
        .expect("set read timeout");
    stream.write_all(request.as_bytes()).expect("write request");
    let mut response = String::new();
    stream
        .read_to_string(&mut response)
        .expect("read response to EOF");
    response
}

fn host_header(addr: SocketAddr) -> String {
    format!("127.0.0.1:{}", addr.port())
}

fn split_response(response: &str) -> (&str, &str) {
    response
        .split_once("\r\n\r\n")
        .expect("response has a header/body separator")
}

#[test]
fn console_index_html_is_served() {
    let addr = start_http();
    let request = format!(
        "GET / HTTP/1.1\r\nHost: {}\r\nConnection: close\r\n\r\n",
        host_header(addr)
    );
    let response = round_trip(addr, &request);
    let (head, body) = split_response(&response);
    assert!(head.starts_with("HTTP/1.1 200 OK"), "head was: {head}");
    assert!(
        head.to_ascii_lowercase()
            .contains("content-type: text/html; charset=utf-8"),
        "head was: {head}"
    );
    assert_eq!(body, INDEX_HTML);
}

#[test]
fn status_endpoint_returns_json() {
    let addr = start_http();
    let request = format!(
        "GET /api/status HTTP/1.1\r\nHost: {}\r\nConnection: close\r\n\r\n",
        host_header(addr)
    );
    let response = round_trip(addr, &request);
    let (head, body) = split_response(&response);
    assert!(head.starts_with("HTTP/1.1 200 OK"), "head was: {head}");
    let value: serde_json::Value = serde_json::from_str(body).expect("status body is JSON");
    assert_eq!(value["ok"], serde_json::Value::Bool(true));
    assert!(value["data"].is_object(), "data was: {}", value["data"]);
}

#[test]
fn rpc_endpoint_returns_json() {
    let addr = start_http();
    let payload = r#"{"op":"get_status","device_id":"local"}"#;
    let request = format!(
        "POST /api/rpc HTTP/1.1\r\nHost: {}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
        host_header(addr),
        payload.len(),
        payload
    );
    let response = round_trip(addr, &request);
    let (head, body) = split_response(&response);
    assert!(head.starts_with("HTTP/1.1 200 OK"), "head was: {head}");
    let value: serde_json::Value = serde_json::from_str(body).expect("rpc body is JSON");
    assert_eq!(value["ok"], serde_json::Value::Bool(true));
}

#[test]
fn non_loopback_http_bind_is_refused_before_listening() {
    let output = Command::new(env!("CARGO_BIN_EXE_mgo-daemon"))
        .args(["--http", "0.0.0.0:0"])
        .output()
        .expect("run mgo-daemon");
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert_eq!(output.status.code(), Some(2), "stderr was: {stderr}");
    assert!(
        stderr.contains("only numeric loopback"),
        "stderr was: {stderr}"
    );
}

#[test]
fn stdio_and_http_are_mutually_exclusive() {
    let output = Command::new(env!("CARGO_BIN_EXE_mgo-daemon"))
        .args(["--stdio", "--http", "127.0.0.1:8788"])
        .output()
        .expect("run mgo-daemon");
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert_eq!(output.status.code(), Some(2), "stderr was: {stderr}");
    assert!(
        stderr.contains("cannot be combined"),
        "stderr was: {stderr}"
    );
}
