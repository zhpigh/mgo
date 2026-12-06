//! A client for the documented WebDriverAgent (WDA) HTTP interface.
//!
//! WDA runs on the device; the host reaches it through the injected
//! [`PortForward`] seam. In production that seam is the usbmux `Connect` to the
//! device's WDA port (the same plumbing `iproxy` performs), so this client
//! speaks HTTP directly over the device socket. In tests the seam is a
//! [`crate::transport::LoopbackPortForward`] to a fake WDA server.
//!
//! Only the documented session and element-action calls are implemented:
//!
//! * `POST /session`
//! * `POST /session/{id}/wda/tap`
//! * `POST /session/{id}/wda/dragfromtoforduration`
//! * `POST /session/{id}/wda/keys`
//! * `POST /session/{id}/wda/pressButton`
//! * `DELETE /session/{id}`
//!
//! Anything else is refused by the adapter rather than guessed at.

use std::{
    sync::{Arc, Mutex},
    time::Duration,
};

use serde_json::{Value, json};

use crate::{
    IosError,
    transport::{Duplex, PortForward, map_io_error},
};

const MAX_HTTP_BYTES: usize = 4 * 1024 * 1024;
/// WDA's documented drag duration, in seconds.
const DRAG_SECONDS: f64 = 0.5;

/// A WDA session and action client for one device port.
#[derive(Clone)]
pub struct WdaClient {
    forward: Arc<dyn PortForward>,
    device_id: String,
    port: u16,
    session: Arc<Mutex<Option<String>>>,
}

impl WdaClient {
    pub fn new(forward: Arc<dyn PortForward>, device_id: impl Into<String>, port: u16) -> Self {
        Self {
            forward,
            device_id: device_id.into(),
            port,
            session: Arc::new(Mutex::new(None)),
        }
    }

    pub fn port(&self) -> u16 {
        self.port
    }

    /// Return the cached WDA session, creating one if necessary.
    pub fn ensure_session(&self, timeout: Duration) -> Result<String, IosError> {
        if timeout.is_zero() {
            return Err(IosError::InvalidRequest);
        }
        if let Some(session) = self
            .session
            .lock()
            .map_err(|_| IosError::BackendFailed)?
            .clone()
        {
            return Ok(session);
        }
        let body = json!({"capabilities": {"alwaysMatch": {}}});
        let response = self.request("POST", "/session", Some(&body), timeout)?;
        let session = response
            .get("sessionId")
            .and_then(Value::as_str)
            .or_else(|| {
                response
                    .get("value")
                    .and_then(|value| value.get("sessionId"))
                    .and_then(Value::as_str)
            })
            .filter(|session| !session.is_empty())
            .ok_or(IosError::BackendFailed)?
            .to_string();
        *self.session.lock().map_err(|_| IosError::BackendFailed)? = Some(session.clone());
        Ok(session)
    }

    /// The currently cached session id, if any. The id is an opaque handle and
    /// is never logged.
    pub fn session_id(&self) -> Option<String> {
        self.session.lock().ok().and_then(|session| session.clone())
    }

    pub fn tap(&self, x: u32, y: u32, timeout: Duration) -> Result<(), IosError> {
        let session = self.ensure_session(timeout)?;
        self.post_expect_ok(
            &format!("/session/{session}/wda/tap"),
            &json!({"x": x, "y": y}),
            timeout,
        )
    }

    pub fn swipe(
        &self,
        x1: u32,
        y1: u32,
        x2: u32,
        y2: u32,
        timeout: Duration,
    ) -> Result<(), IosError> {
        let session = self.ensure_session(timeout)?;
        self.post_expect_ok(
            &format!("/session/{session}/wda/dragfromtoforduration"),
            &json!({
                "fromX": x1,
                "fromY": y1,
                "toX": x2,
                "toY": y2,
                "duration": DRAG_SECONDS,
            }),
            timeout,
        )
    }

    pub fn type_text(&self, text: &str, timeout: Duration) -> Result<(), IosError> {
        let session = self.ensure_session(timeout)?;
        self.post_expect_ok(
            &format!("/session/{session}/wda/keys"),
            &json!({"value": [text]}),
            timeout,
        )
    }

    pub fn press_button(&self, name: &str, timeout: Duration) -> Result<(), IosError> {
        let session = self.ensure_session(timeout)?;
        self.post_expect_ok(
            &format!("/session/{session}/wda/pressButton"),
            &json!({"name": name}),
            timeout,
        )
    }

    /// Best-effort session teardown. Failures are not propagated because the
    /// device may already be gone; the transport is closing anyway.
    pub fn end_session(&self, timeout: Duration) {
        let session = self.session.lock().ok().and_then(|mut slot| slot.take());
        if let Some(session) = session {
            let _ = self.request("DELETE", &format!("/session/{session}"), None, timeout);
        }
    }

    fn post_expect_ok(&self, path: &str, body: &Value, timeout: Duration) -> Result<(), IosError> {
        let result = self.request("POST", path, Some(body), timeout);
        if matches!(result, Err(IosError::StaleSession))
            && let Ok(mut session) = self.session.lock()
        {
            *session = None;
        }
        result.map(|_| ())
    }

    fn request(
        &self,
        method: &str,
        path: &str,
        body: Option<&Value>,
        timeout: Duration,
    ) -> Result<Value, IosError> {
        if timeout.is_zero() {
            return Err(IosError::InvalidRequest);
        }
        let body = match body {
            Some(value) => serde_json::to_vec(value).map_err(|_| IosError::InvalidData)?,
            None => Vec::new(),
        };
        let mut stream = self.forward.open(&self.device_id, self.port, timeout)?;
        stream.set_timeouts(timeout)?;
        let mut request = format!(
            "{method} {path} HTTP/1.1\r\n\
             Host: 127.0.0.1\r\n\
             Accept: application/json\r\n\
             Content-Type: application/json\r\n\
             Content-Length: {}\r\n\
             Connection: close\r\n\
             \r\n",
            body.len()
        )
        .into_bytes();
        request.extend_from_slice(&body);
        stream.write_all(&request).map_err(map_io_error)?;
        stream.flush().map_err(map_io_error)?;
        let response = read_http_response(stream.as_mut())?;
        parse_wda_response(response)
    }
}

struct HttpResponse {
    status: u16,
    body: Vec<u8>,
}

fn read_http_response(stream: &mut dyn Duplex) -> Result<HttpResponse, IosError> {
    let mut buffer = Vec::new();
    let mut chunk = [0u8; 4096];
    let header_end = loop {
        if let Some(index) = find_bytes(&buffer, b"\r\n\r\n") {
            break index + 4;
        }
        if buffer.len() > MAX_HTTP_BYTES {
            return Err(IosError::InvalidData);
        }
        let read = stream.read(&mut chunk).map_err(map_io_error)?;
        if read == 0 {
            return Err(IosError::TransportDisconnected);
        }
        buffer.extend_from_slice(&chunk[..read]);
    };

    let headers = std::str::from_utf8(&buffer[..header_end]).map_err(|_| IosError::InvalidData)?;
    let mut lines = headers.split("\r\n");
    let status_line = lines.next().ok_or(IosError::InvalidData)?;
    let mut status_parts = status_line.split_whitespace();
    let version = status_parts.next().ok_or(IosError::InvalidData)?;
    if !version.starts_with("HTTP/") {
        return Err(IosError::InvalidData);
    }
    let status = status_parts
        .next()
        .ok_or(IosError::InvalidData)?
        .parse::<u16>()
        .map_err(|_| IosError::InvalidData)?;
    let mut content_length = None;
    for line in lines {
        if line.is_empty() {
            continue;
        }
        if let Some((name, value)) = line.split_once(':')
            && name.eq_ignore_ascii_case("content-length")
        {
            content_length = Some(
                value
                    .trim()
                    .parse::<usize>()
                    .map_err(|_| IosError::InvalidData)?,
            );
        }
    }

    let mut body = buffer[header_end..].to_vec();
    match content_length {
        Some(length) => {
            if length > MAX_HTTP_BYTES {
                return Err(IosError::InvalidData);
            }
            while body.len() < length {
                let read = stream.read(&mut chunk).map_err(map_io_error)?;
                if read == 0 {
                    return Err(IosError::TransportDisconnected);
                }
                body.extend_from_slice(&chunk[..read]);
            }
            body.truncate(length);
        }
        None => loop {
            let read = stream.read(&mut chunk).map_err(map_io_error)?;
            if read == 0 {
                break;
            }
            body.extend_from_slice(&chunk[..read]);
            if body.len() > MAX_HTTP_BYTES {
                return Err(IosError::InvalidData);
            }
        },
    }
    Ok(HttpResponse { status, body })
}

fn parse_wda_response(response: HttpResponse) -> Result<Value, IosError> {
    let value: Value = if response.body.is_empty() {
        Value::Null
    } else {
        serde_json::from_slice(&response.body).map_err(|_| IosError::InvalidData)?
    };
    if (200..300).contains(&response.status) {
        // WDA reports action-level failures inside a 200 body.
        if let Some(error) = value
            .get("value")
            .and_then(|value| value.get("error"))
            .and_then(Value::as_str)
        {
            return Err(map_wda_action_error(error));
        }
        return Ok(value);
    }
    let error = value
        .get("value")
        .and_then(|value| value.get("error"))
        .and_then(Value::as_str)
        .or_else(|| value.get("value").and_then(Value::as_str))
        .unwrap_or_default();
    Err(map_wda_status(response.status, error))
}

fn map_wda_action_error(error: &str) -> IosError {
    let error = error.to_ascii_lowercase();
    if error.contains("invalid session id") {
        IosError::StaleSession
    } else if error.contains("not implemented")
        || error.contains("unknown command")
        || error.contains("unsupported")
    {
        IosError::Unsupported
    } else {
        IosError::BackendFailed
    }
}

fn map_wda_status(status: u16, error: &str) -> IosError {
    let error = error.to_ascii_lowercase();
    if status == 404 || error.contains("invalid session id") {
        return IosError::StaleSession;
    }
    if error.contains("not implemented")
        || error.contains("unknown command")
        || error.contains("unsupported")
    {
        return IosError::Unsupported;
    }
    match status {
        400 | 422 => IosError::InvalidRequest,
        401 | 403 => IosError::PermissionDenied,
        408 | 504 => IosError::Timeout,
        503 => IosError::CapabilityUnavailable,
        _ => IosError::BackendFailed,
    }
}

fn find_bytes(haystack: &[u8], needle: &[u8]) -> Option<usize> {
    haystack
        .windows(needle.len())
        .position(|window| window == needle)
}

#[cfg(test)]
mod tests {
    use std::{
        io::{Read, Write},
        net::{TcpListener, TcpStream},
        sync::{
            Arc,
            mpsc::{self, Receiver},
        },
        thread,
        time::Duration,
    };

    use super::*;
    use crate::transport::LoopbackPortForward;

    const TIMEOUT: Duration = Duration::from_secs(1);
    const SESSION_RESPONSE: &str = r#"{"value":{"sessionId":"fake-session"}}"#;
    const ACTION_OK: &str = r#"{"value":null,"status":0}"#;

    #[derive(Debug)]
    struct RecordedRequest {
        method: String,
        path: String,
        body: Vec<u8>,
    }

    struct FakeWda {
        address: std::net::SocketAddr,
        requests: Receiver<RecordedRequest>,
        handle: Option<thread::JoinHandle<()>>,
    }

    impl FakeWda {
        fn start(connections: usize, action_status: u16, action_body: &'static str) -> Self {
            let listener = TcpListener::bind("127.0.0.1:0").unwrap();
            let address = listener.local_addr().unwrap();
            let (sender, requests) = mpsc::channel();
            let handle = thread::spawn(move || {
                for _ in 0..connections {
                    let Ok((mut stream, _)) = listener.accept() else {
                        break;
                    };
                    let request = read_request(&mut stream);
                    let (status, body) = if request.method == "POST" && request.path == "/session" {
                        (200, SESSION_RESPONSE)
                    } else {
                        (action_status, action_body)
                    };
                    let _ = sender.send(request);
                    write_response(&mut stream, status, body);
                }
            });
            Self {
                address,
                requests,
                handle: Some(handle),
            }
        }

        fn client(&self) -> WdaClient {
            WdaClient::new(
                Arc::new(LoopbackPortForward::new(self.address)),
                "device-1",
                crate::usbmux::WDA_PORT,
            )
        }

        fn request(&self) -> RecordedRequest {
            self.requests
                .recv_timeout(Duration::from_secs(2))
                .expect("recorded WDA request")
        }
    }

    impl Drop for FakeWda {
        fn drop(&mut self) {
            if let Some(handle) = self.handle.take() {
                let _ = handle.join();
            }
        }
    }

    fn read_request(stream: &mut TcpStream) -> RecordedRequest {
        let mut buffer = Vec::new();
        let mut chunk = [0u8; 1024];
        let header_end = loop {
            if let Some(index) = find_bytes(&buffer, b"\r\n\r\n") {
                break index + 4;
            }
            let read = stream.read(&mut chunk).expect("read request");
            assert_ne!(read, 0, "incomplete HTTP request");
            buffer.extend_from_slice(&chunk[..read]);
        };
        let headers = String::from_utf8(buffer[..header_end].to_vec()).expect("ascii headers");
        let mut lines = headers.split("\r\n");
        let request_line = lines.next().expect("request line");
        let mut parts = request_line.split_whitespace();
        let method = parts.next().expect("method").to_string();
        let path = parts.next().expect("path").to_string();
        let mut content_length = 0;
        for line in lines {
            if let Some((name, value)) = line.split_once(':')
                && name.eq_ignore_ascii_case("content-length")
            {
                content_length = value.trim().parse().expect("content length");
            }
        }
        let mut body = buffer[header_end..].to_vec();
        while body.len() < content_length {
            let read = stream.read(&mut chunk).expect("read body");
            assert_ne!(read, 0, "incomplete HTTP body");
            body.extend_from_slice(&chunk[..read]);
        }
        body.truncate(content_length);
        RecordedRequest { method, path, body }
    }

    fn write_response(stream: &mut TcpStream, status: u16, body: &str) {
        let response = format!(
            "HTTP/1.1 {status} X\r\n\
             Content-Type: application/json\r\n\
             Content-Length: {}\r\n\
             Connection: close\r\n\
             \r\n\
             {body}",
            body.len()
        );
        let _ = stream.write_all(response.as_bytes());
        let _ = stream.flush();
    }

    #[test]
    fn tap_envelope_arrives_exactly_as_sent() {
        let server = FakeWda::start(2, 200, ACTION_OK);
        server.client().tap(10, 20, TIMEOUT).expect("tap");
        let session = server.request();
        assert_eq!(session.method, "POST");
        assert_eq!(session.path, "/session");
        let tap = server.request();
        assert_eq!(tap.method, "POST");
        assert_eq!(tap.path, "/session/fake-session/wda/tap");
        assert_eq!(
            tap.body,
            serde_json::to_vec(&json!({"x": 10, "y": 20})).unwrap()
        );
        assert_eq!(
            serde_json::from_slice::<Value>(&tap.body).unwrap(),
            json!({"x": 10, "y": 20})
        );
    }

    #[test]
    fn swipe_keys_and_button_use_the_documented_endpoints() {
        let server = FakeWda::start(4, 200, ACTION_OK);
        let client = server.client();
        client.swipe(1, 2, 3, 4, TIMEOUT).expect("swipe");
        client.type_text("mgo", TIMEOUT).expect("keys");
        client.press_button("home", TIMEOUT).expect("button");

        let _session = server.request();
        let swipe = server.request();
        assert_eq!(
            swipe.path,
            "/session/fake-session/wda/dragfromtoforduration"
        );
        assert_eq!(
            serde_json::from_slice::<Value>(&swipe.body).unwrap(),
            json!({"fromX": 1, "fromY": 2, "toX": 3, "toY": 4, "duration": 0.5})
        );

        let keys = server.request();
        assert_eq!(keys.path, "/session/fake-session/wda/keys");
        assert_eq!(
            serde_json::from_slice::<Value>(&keys.body).unwrap(),
            json!({"value": ["mgo"]})
        );

        let button = server.request();
        assert_eq!(button.path, "/session/fake-session/wda/pressButton");
        assert_eq!(
            serde_json::from_slice::<Value>(&button.body).unwrap(),
            json!({"name": "home"})
        );
    }

    #[test]
    fn an_invalid_session_clears_the_cached_session() {
        let server = FakeWda::start(2, 404, r#"{"value":{"error":"invalid session id"}}"#);
        let client = server.client();
        assert_eq!(client.tap(1, 1, TIMEOUT), Err(IosError::StaleSession));
        let _session = server.request();
        let _action = server.request();
        assert_eq!(client.session_id(), None);
    }

    #[test]
    fn a_server_error_is_not_a_success() {
        let server = FakeWda::start(2, 500, r#"{"value":{"error":"boom"}}"#);
        let client = server.client();
        assert_eq!(client.tap(1, 1, TIMEOUT), Err(IosError::BackendFailed));
        let _session = server.request();
        let _action = server.request();
    }

    #[test]
    fn connection_refused_is_capability_unavailable() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let address = listener.local_addr().unwrap();
        drop(listener);
        let client = WdaClient::new(
            Arc::new(LoopbackPortForward::new(address)),
            "device-1",
            crate::usbmux::WDA_PORT,
        );
        assert_eq!(
            client.ensure_session(TIMEOUT),
            Err(IosError::CapabilityUnavailable)
        );
    }

    #[test]
    fn a_silent_server_times_out() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let address = listener.local_addr().unwrap();
        let handle = thread::spawn(move || {
            let (_stream, _) = listener.accept().unwrap();
            thread::sleep(Duration::from_millis(400));
        });
        let client = WdaClient::new(
            Arc::new(LoopbackPortForward::new(address)),
            "device-1",
            crate::usbmux::WDA_PORT,
        );
        assert_eq!(
            client.ensure_session(Duration::from_millis(100)),
            Err(IosError::Timeout)
        );
        let _ = handle.join();
    }

    #[test]
    fn http_response_parsing_handles_a_body_without_length() {
        let raw = b"HTTP/1.1 200 OK\r\nConnection: close\r\n\r\n{\"value\":1}";
        let mut cursor = std::io::Cursor::new(raw.to_vec());
        let response = read_http_response(&mut cursor).expect("response");
        assert_eq!(response.status, 200);
        assert_eq!(response.body, b"{\"value\":1}");
    }

    #[test]
    fn status_mapping_is_specific() {
        assert_eq!(map_wda_status(404, ""), IosError::StaleSession);
        assert_eq!(map_wda_status(400, ""), IosError::InvalidRequest);
        assert_eq!(map_wda_status(403, ""), IosError::PermissionDenied);
        assert_eq!(map_wda_status(503, ""), IosError::CapabilityUnavailable);
        assert_eq!(map_wda_status(500, "boom"), IosError::BackendFailed);
        assert_eq!(
            map_wda_status(500, "unknown command: foo"),
            IosError::Unsupported
        );
    }
}
