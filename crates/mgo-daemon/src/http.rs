use mgo_core::Controller;
use mgo_protocol::{Request, Response, handle as handle_request, redact_action};
use std::{
    io::{self, BufRead, BufReader, Write},
    net::{SocketAddr, TcpListener, TcpStream},
    thread,
    time::Duration,
};

pub const INDEX_HTML: &str = include_str!("../../../apps/mgo-desktop/index.html");
const MAX_HEADER_BYTES: usize = 16 * 1024;
const MAX_BODY_BYTES: usize = 65_536;

/// A daemon-owned extension for a narrowly scoped RPC surface.
///
/// The ordinary HTTP listener remains backed by the legacy controller. A
/// platform lane may install one bridge for its own already-authenticated
/// session. The bridge sees the raw body only after the HTTP host, origin and
/// content-type checks, and it must return `None` for requests it does not own.
pub trait RpcBridge: Send + Sync {
    fn handle_rpc(&self, body: &[u8]) -> Option<(u16, Vec<u8>)>;
}

pub fn serve(listener: TcpListener, core: Controller) {
    serve_with_bridge(listener, core, None);
}

pub fn serve_with_bridge(
    listener: TcpListener,
    core: Controller,
    bridge: Option<std::sync::Arc<dyn RpcBridge>>,
) {
    serve_incoming(listener.incoming(), core, bridge);
    drop(listener);
}

fn serve_incoming<I>(incoming: I, core: Controller, bridge: Option<std::sync::Arc<dyn RpcBridge>>)
where
    I: IntoIterator<Item = io::Result<TcpStream>>,
{
    for stream in incoming {
        match stream {
            Ok(stream) => {
                let core = core.clone();
                let bridge = bridge.clone();
                thread::spawn(move || handle(stream, core, bridge.as_deref()));
            }
            Err(error) => {
                eprintln!("http accept error: {error}");
                break;
            }
        }
    }
}

struct HttpRequest {
    method: String,
    path: String,
    headers: Vec<(String, String)>,
    body: Vec<u8>,
}

fn read_line_limited<R: BufRead>(reader: &mut R, max: usize) -> io::Result<Vec<u8>> {
    let mut line = Vec::with_capacity(max.min(8 * 1024));
    loop {
        let available = reader.fill_buf()?;
        if available.is_empty() {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "incomplete line",
            ));
        }
        let newline = available.iter().position(|byte| *byte == b'\n');
        let needed = newline.map_or(available.len(), |index| index + 1);
        if line.len() + needed > max {
            return Err(io::Error::new(io::ErrorKind::InvalidData, "line too long"));
        }
        line.extend_from_slice(&available[..needed]);
        reader.consume(needed);
        if newline.is_some() {
            return Ok(line);
        }
    }
}

fn read_request<R: BufRead>(reader: &mut R) -> io::Result<HttpRequest> {
    let request_line = read_line_limited(reader, 8 * 1024)?;
    let request_line = String::from_utf8(request_line)
        .map_err(|_| io::Error::new(io::ErrorKind::InvalidData, "utf8"))?;
    let mut parts = request_line.split_whitespace();
    let method = parts.next().ok_or_else(|| invalid("method"))?.to_string();
    let path = parts.next().ok_or_else(|| invalid("path"))?.to_string();
    let version = parts.next().ok_or_else(|| invalid("version"))?;
    if parts.next().is_some() || (version != "HTTP/1.1" && version != "HTTP/1.0") {
        return Err(invalid("request line"));
    }

    let mut content_length = 0usize;
    let mut content_length_seen = false;
    let mut content_type = None;
    let mut host = None;
    let mut origin = None;
    let mut header_bytes = 0usize;
    let mut header_count = 0usize;
    loop {
        let line = read_line_limited(reader, 8 * 1024)?;
        header_bytes += line.len();
        header_count += 1;
        if header_bytes > MAX_HEADER_BYTES || header_count > 64 {
            return Err(invalid("headers too large"));
        }
        if line == b"\r\n" || line == b"\n" {
            break;
        }
        let line = String::from_utf8(line)
            .map_err(|_| io::Error::new(io::ErrorKind::InvalidData, "header utf8"))?;
        let (name, value) = line.split_once(':').ok_or_else(|| invalid("header"))?;
        let name = name.trim();
        let value = value.trim();
        if name.eq_ignore_ascii_case("transfer-encoding") {
            return Err(invalid("transfer encoding is not supported"));
        }
        if name.eq_ignore_ascii_case("content-length") {
            if content_length_seen {
                return Err(invalid("duplicate content length"));
            }
            content_length_seen = true;
            content_length = value
                .parse::<usize>()
                .map_err(|_| invalid("content length"))?;
        }
        if name.eq_ignore_ascii_case("content-type") {
            if content_type.is_some() {
                return Err(invalid("duplicate content type"));
            }
            content_type = Some(value.to_string());
        }
        if name.eq_ignore_ascii_case("host") {
            if host.is_some() {
                return Err(invalid("duplicate host"));
            }
            host = Some(value.to_string());
        }
        if name.eq_ignore_ascii_case("origin") {
            if origin.is_some() {
                return Err(invalid("duplicate origin"));
            }
            origin = Some(value.to_string());
        }
    }
    if content_length > MAX_BODY_BYTES {
        return Err(invalid("body too large"));
    }
    let mut body = vec![0u8; content_length];
    reader.read_exact(&mut body)?;
    Ok(HttpRequest {
        method,
        path,
        headers: vec![
            ("host".into(), host.unwrap_or_default()),
            ("origin".into(), origin.unwrap_or_default()),
            ("content-type".into(), content_type.unwrap_or_default()),
        ],
        body,
    })
}

fn invalid(message: &'static str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, message)
}

fn header<'a>(request: &'a HttpRequest, name: &str) -> &'a str {
    request
        .headers
        .iter()
        .find(|(key, _)| key.eq_ignore_ascii_case(name))
        .map(|(_, value)| value.as_str())
        .unwrap_or("")
}

fn split_authority(authority: &str) -> Option<(&str, u16)> {
    let authority = authority.trim();
    if authority.is_empty()
        || authority.contains('/')
        || authority.contains('@')
        || authority.chars().any(char::is_whitespace)
    {
        return None;
    }
    if let Some(rest) = authority.strip_prefix('[') {
        let (host, port) = rest.split_once("]:")?;
        if host.is_empty() {
            return None;
        }
        Some((host, port.parse().ok()?))
    } else if let Some((host, port)) = authority.rsplit_once(':') {
        if host.is_empty() || port.is_empty() {
            return None;
        }
        Some((host, port.parse().ok()?))
    } else {
        Some((authority, 80))
    }
}

fn valid_loopback_host(authority: &str, local: SocketAddr) -> bool {
    let Some((host, port)) = split_authority(authority) else {
        return false;
    };
    let host_matches = host.eq_ignore_ascii_case("localhost") || host == local.ip().to_string();
    host_matches && port == local.port()
}

fn valid_origin(origin: &str, host: &str) -> bool {
    if origin.is_empty() {
        return true;
    }
    let Some(authority) = origin.strip_prefix("http://") else {
        return false;
    };
    if authority.contains('/') || authority.contains('?') || authority.contains('#') {
        return false;
    }
    match (split_authority(authority), split_authority(host)) {
        (Some((origin_host, origin_port)), Some((host_name, host_port))) => {
            origin_host.eq_ignore_ascii_case(host_name) && origin_port == host_port
        }
        _ => false,
    }
}

fn validate_http_request(
    request: &HttpRequest,
    local: SocketAddr,
) -> Result<(), (u16, &'static str)> {
    let host = header(request, "host");
    if !valid_loopback_host(host, local) {
        return Err((403, "invalid_host"));
    }
    if !valid_origin(header(request, "origin"), host) {
        return Err((403, "cross_origin_request"));
    }
    if request.method == "POST"
        && request.path.split('?').next() == Some("/api/rpc")
        && !header(request, "content-type")
            .split(';')
            .next()
            .is_some_and(|value| value.trim().eq_ignore_ascii_case("application/json"))
    {
        return Err((415, "unsupported_media_type"));
    }
    Ok(())
}

fn handle(stream: std::net::TcpStream, core: Controller, bridge: Option<&dyn RpcBridge>) {
    let _ = stream.set_read_timeout(Some(Duration::from_secs(5)));
    let _ = stream.set_write_timeout(Some(Duration::from_secs(5)));
    let local = match stream.local_addr() {
        Ok(local) => local,
        Err(_) => return,
    };
    let mut writer = match stream.try_clone() {
        Ok(writer) => writer,
        Err(_) => return,
    };
    let mut reader = BufReader::new(stream);
    let request = match read_request(&mut reader) {
        Ok(request) => request,
        Err(_) => {
            let _ = write_response(
                &mut writer,
                400,
                "application/json",
                &serde_json::to_vec(&Response::error("invalid_http_request")).unwrap(),
            );
            return;
        }
    };
    if let Err((status, code)) = validate_http_request(&request, local) {
        let _ = write_response(
            &mut writer,
            status,
            "application/json",
            &serde_json::to_vec(&Response::error(code)).unwrap(),
        );
        return;
    }
    let path = request.path.split('?').next().unwrap_or("/");
    let (status, content_type, body) = match (request.method.as_str(), path) {
        ("GET", "/") | ("GET", "/index.html") => (
            200,
            "text/html; charset=utf-8",
            INDEX_HTML.as_bytes().to_vec(),
        ),
        ("GET", "/api/status") => json_response(handle_request(
            Request::GetStatus {
                device_id: "local".into(),
            },
            &core,
        )),
        ("GET", "/api/backend") => json_response(handle_request(
            Request::GetBackend {
                device_id: "local".into(),
            },
            &core,
        )),
        ("POST", "/api/rpc") => {
            if let Some((status, body)) = bridge.and_then(|bridge| bridge.handle_rpc(&request.body))
            {
                (status, "application/json", body)
            } else {
                match serde_json::from_slice::<Request>(&request.body) {
                    Ok(request) => {
                        if let Request::Execute { action, .. }
                        | Request::HumanInput { action, .. } = &request
                        {
                            eprintln!("mock action: {}", redact_action(action));
                        }
                        json_response(handle_request(request, &core))
                    }
                    Err(_) => (
                        400,
                        "application/json",
                        serde_json::to_vec(&Response::error("invalid_request")).unwrap(),
                    ),
                }
            }
        }
        ("GET", _) | ("POST", _) => (
            404,
            "application/json",
            serde_json::to_vec(&Response::error("not_found")).unwrap(),
        ),
        _ => (
            405,
            "application/json",
            serde_json::to_vec(&Response::error("method_not_allowed")).unwrap(),
        ),
    };
    let _ = write_response(&mut writer, status, content_type, &body);
}

fn json_response(response: Response) -> (u16, &'static str, Vec<u8>) {
    (
        200,
        "application/json",
        serde_json::to_vec(&response).unwrap(),
    )
}

fn write_response(
    writer: &mut impl Write,
    status: u16,
    content_type: &str,
    body: &[u8],
) -> io::Result<()> {
    let reason = match status {
        200 => "OK",
        400 => "Bad Request",
        403 => "Forbidden",
        404 => "Not Found",
        405 => "Method Not Allowed",
        415 => "Unsupported Media Type",
        _ => "Error",
    };
    write!(
        writer,
        "HTTP/1.1 {status} {reason}\r\nContent-Type: {content_type}\r\nContent-Length: {}\r\nCache-Control: no-store\r\nX-Content-Type-Options: nosniff\r\nConnection: close\r\n\r\n",
        body.len()
    )?;
    writer.write_all(body)?;
    writer.flush()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Cursor;

    #[test]
    fn http_parser_accepts_bounded_json_post() {
        let body = r#"{"op":"list_devices"}"#;
        let wire = format!(
            "POST /api/rpc HTTP/1.1\r\nHost: localhost\r\nContent-Length: {}\r\n\r\n{}",
            body.len(),
            body
        );
        let request = read_request(&mut Cursor::new(wire)).unwrap();
        assert_eq!(request.method, "POST");
        assert_eq!(request.path, "/api/rpc");
        assert_eq!(request.body, body.as_bytes());
    }

    #[test]
    fn http_parser_rejects_oversized_and_malformed_requests() {
        let oversized = format!(
            "POST /api/rpc HTTP/1.1\r\nContent-Length: {}\r\n\r\n",
            MAX_BODY_BYTES + 1
        );
        assert!(read_request(&mut Cursor::new(oversized)).is_err());
        assert!(read_request(&mut Cursor::new("not http\r\n\r\n")).is_err());
        assert!(
            read_request(&mut Cursor::new(
                "POST / HTTP/1.1\r\nTransfer-Encoding: chunked\r\n\r\n"
            ))
            .is_err()
        );
        assert!(
            read_request(&mut Cursor::new(
                "GET / HTTP/1.1\r\nHost: localhost\r\nHost: evil.example\r\n\r\n"
            ))
            .is_err()
        );
    }

    #[test]
    fn fatal_accept_error_stops_the_http_serving_loop() {
        let mut incoming = vec![
            Err(io::Error::other("injected accept failure")),
            Err(io::Error::other("must not be consumed")),
        ]
        .into_iter();
        serve_incoming(&mut incoming, Controller::new(None), None);
        assert!(
            incoming.next().is_some(),
            "a fatal accept error must stop the loop instead of hot-looping"
        );
    }

    #[test]
    fn http_validation_enforces_loopback_host_origin_and_json_rpc() {
        let local: SocketAddr = "127.0.0.1:8788".parse().unwrap();
        let request = |host: &str, origin: &str, content_type: &str| HttpRequest {
            method: "POST".into(),
            path: "/api/rpc".into(),
            headers: vec![
                ("host".into(), host.into()),
                ("origin".into(), origin.into()),
                ("content-type".into(), content_type.into()),
            ],
            body: b"{}".to_vec(),
        };
        assert!(
            validate_http_request(&request("127.0.0.1:8788", "", "application/json"), local)
                .is_ok()
        );
        assert!(
            validate_http_request(
                &request(
                    "127.0.0.1:8788",
                    "http://127.0.0.1:8788",
                    "application/json; charset=utf-8",
                ),
                local,
            )
            .is_ok()
        );
        assert_eq!(
            validate_http_request(
                &request("127.0.0.1:8788", "http://evil.example", "application/json"),
                local,
            ),
            Err((403, "cross_origin_request"))
        );
        assert_eq!(
            validate_http_request(&request("evil.example", "", "application/json"), local,),
            Err((403, "invalid_host"))
        );
        assert_eq!(
            validate_http_request(&request("127.0.0.1:8788", "", "text/plain"), local,),
            Err((415, "unsupported_media_type"))
        );
        let ipv6: SocketAddr = "[::1]:8788".parse().unwrap();
        assert!(valid_loopback_host("[::1]:8788", ipv6));
    }
}
