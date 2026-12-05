use mgo_core::{Action, Backend, Capability, ControlError, Controller};
use mgo_protocol::{Request, handle, redact_text};
use std::{
    io::{BufRead, BufReader, Write},
    net::TcpListener,
    sync::Arc,
    thread,
    time::Duration,
};
struct MockBackend;
impl Backend for MockBackend {
    fn capabilities(&self) -> Vec<Capability> {
        vec![
            Capability::ScreenStream,
            Capability::Touch,
            Capability::TextInput,
            Capability::KeyInput,
        ]
    }
    fn execute(&self, a: &Action, _: Duration) -> Result<(), ControlError> {
        println!("{}", mgo_protocol::redact_action(a));
        Ok(())
    }
}
fn respond(line: &str, core: &Controller) -> mgo_protocol::Response {
    if line.len() > 65536 {
        return mgo_protocol::Response {
            ok: false,
            data: serde_json::json!({"error":"request_too_large"}),
        };
    }
    let req: Request = match serde_json::from_str(line) {
        Ok(r) => r,
        Err(_) => {
            return mgo_protocol::Response {
                ok: false,
                data: serde_json::json!({"error":"invalid_request"}),
            };
        }
    };
    handle(req, core)
}
fn main() {
    let args: Vec<String> = std::env::args().collect();
    let bind = args.get(1).map(String::as_str).unwrap_or("127.0.0.1:8787");
    if !bind.starts_with("127.0.0.1:") && bind != "[::1]:8787" {
        eprintln!("only loopback is allowed");
        std::process::exit(2)
    }
    let listener = TcpListener::bind(bind).expect("bind");
    let core = Controller::new(Some(Arc::new(MockBackend)));
    println!("mgo-daemon {bind} mock-only");
    if args.iter().any(|a| a == "--stdio") {
        for line in BufReader::new(std::io::stdin()).lines() {
            match line {
                Ok(l) => println!(
                    "{}",
                    serde_json::to_string(&respond(&redact_text(&l), &core)).unwrap()
                ),
                Err(e) => {
                    eprintln!("stdin error {e}");
                    break;
                }
            }
        }
        return;
    }
    for stream in listener.incoming() {
        match stream {
            Ok(stream) => {
                stream.set_read_timeout(Some(Duration::from_secs(30))).ok();
                let core = core.clone();
                thread::spawn(move || {
                    let mut writer = stream.try_clone().expect("clone");
                    let reader = BufReader::new(stream);
                    for line in reader.lines() {
                        match line {
                            Ok(l) => {
                                let resp = respond(&redact_text(&l), &core);
                                let _ =
                                    writeln!(writer, "{}", serde_json::to_string(&resp).unwrap());
                                let _ = writer.flush();
                            }
                            Err(_) => break,
                        }
                    }
                });
            }
            Err(e) => eprintln!("accept {e}"),
        }
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn eof_and_large_input_terminate() {
        let core = Controller::new(Some(Arc::new(MockBackend)));
        assert!(!respond(&"x".repeat(70000), &core).ok);
        assert!(!respond("{", &core).ok);
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        drop(listener);
    }
}
