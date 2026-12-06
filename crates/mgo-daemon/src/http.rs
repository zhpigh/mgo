use mgo_core::Controller;
use mgo_protocol::{Request, Response, handle as handle_request, redact_action};
use std::{
    io::{self, BufRead, BufReader, Write},
    net::TcpListener,
    thread,
    time::Duration,
};

pub const INDEX_HTML: &str = include_str!("../../../apps/mgo-desktop/index.html");
const MAX_HEADER_BYTES: usize = 16 * 1024;
const MAX_BODY_BYTES: usize = 65_536;

pub fn serve(listener: TcpListener, core: Controller) {
    for stream in listener.incoming() {
        match stream {
            Ok(stream) => {
                let core = core.clone();
                thread::spawn(move || handle(stream, core));
            }
            Err(error) => eprintln!("http accept error: {error}"),
        }
    }
}

struct HttpRequest {
    method: String,
    path: String,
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
        if name.eq_ignore_ascii_case("transfer-encoding") {
            return Err(invalid("transfer encoding is not supported"));
        }
        if name.eq_ignore_ascii_case("content-length") {
            content_length = value
                .trim()
                .parse::<usize>()
                .map_err(|_| invalid("content length"))?;
        }
    }
    if content_length > MAX_BODY_BYTES {
        return Err(invalid("body too large"));
    }
    let mut body = vec![0u8; content_length];
    reader.read_exact(&mut body)?;
    Ok(HttpRequest { method, path, body })
}

fn invalid(message: &'static str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, message)
}

fn handle(stream: std::net::TcpStream, core: Controller) {
    let _ = stream.set_read_timeout(Some(Duration::from_secs(5)));
    let _ = stream.set_write_timeout(Some(Duration::from_secs(5)));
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
        ("POST", "/api/rpc") => match serde_json::from_slice::<Request>(&request.body) {
            Ok(request) => {
                if let Request::Execute { action, .. } | Request::HumanInput { action, .. } =
                    &request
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
        },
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
        404 => "Not Found",
        405 => "Method Not Allowed",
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
    }
}
