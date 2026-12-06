mod desktop;
mod phase1;

use mgo_client::DaemonClient;
use mgo_core::Action;
use mgo_protocol::Request;
use serde_json::json;
use std::{
    env,
    io::{self, BufRead},
    net::SocketAddr,
    process,
};

const MAX_TEXT_BYTES: usize = 65_536;

const USAGE: &str = "mgo — mock-only shared phone-control client

Usage:
  mgo phase1 <command> [options]   Additive Phase 1 phone-control surface
  mgo desktop <command> [options]  Additive desktop-direction surface
  mgo [--addr 127.0.0.1:8787] list-devices|status|backend
  mgo [--addr ADDR] acquire [ttl_ms] [actor_id]
  mgo [--addr ADDR] release <lease_id> <fence> <session_id>
  mgo [--addr ADDR] takeover|release-human|pause|resume|reconnect
  mgo [--addr ADDR] tap <lease_id> <fence> <session_id> <x> <y> [timeout_ms]
  mgo [--addr ADDR] swipe <lease_id> <fence> <session_id> <x1> <y1> <x2> <y2> [timeout_ms]
  mgo [--addr ADDR] input-text <lease_id> <fence> <session_id> [timeout_ms] < text
  mgo [--addr ADDR] press-key <lease_id> <fence> <session_id> <key> [timeout_ms]
  mgo [--addr ADDR] human-tap <x> <y> [timeout_ms]
  mgo [--addr ADDR] human-swipe <x1> <y1> <x2> <y2> [timeout_ms]
  mgo [--addr ADDR] human-text [timeout_ms] < text
  mgo [--addr ADDR] human-key <key> [timeout_ms]

All commands connect to the running daemon. Coordinates are mock-device coordinates,
never desktop/window coordinates. Text is read from stdin and is never echoed.";

fn number<T: std::str::FromStr>(value: &str, name: &str) -> Result<T, String> {
    value
        .parse()
        .map_err(|_| format!("invalid {name}: {value}"))
}

fn text_from_stdin() -> Result<String, String> {
    let stdin = io::stdin();
    let mut reader = stdin.lock();
    let mut bytes = Vec::with_capacity(MAX_TEXT_BYTES.min(8 * 1024));
    loop {
        let available = reader
            .fill_buf()
            .map_err(|error| format!("stdin: {error}"))?;
        if available.is_empty() {
            break;
        }
        let newline = available.iter().position(|byte| *byte == b'\n');
        let needed = newline.map_or(available.len(), |index| index + 1);
        if bytes.len() + needed > MAX_TEXT_BYTES {
            return Err("text input exceeds 64 KiB".into());
        }
        bytes.extend_from_slice(&available[..needed]);
        reader.consume(needed);
        if newline.is_some() {
            break;
        }
    }
    let text = String::from_utf8(bytes).map_err(|_| "stdin is not valid UTF-8".to_string())?;
    Ok(text.trim_end_matches(['\r', '\n']).to_string())
}

fn request(command: &str, args: &[String]) -> Result<Request, String> {
    let device = || "local".to_string();
    let timeout = |values: &[String], required: usize| -> Result<u64, String> {
        if values.len() == required {
            Ok(2_000)
        } else if values.len() == required + 1 {
            number(&values[required], "timeout_ms")
        } else {
            Err("wrong number of arguments".into())
        }
    };
    match command {
        "list-devices" => Ok(Request::ListDevices),
        "status" => Ok(Request::GetStatus {
            device_id: device(),
        }),
        "backend" => Ok(Request::GetBackend {
            device_id: device(),
        }),
        "acquire" => {
            let ttl_ms = args
                .first()
                .map(|v| number(v, "ttl_ms"))
                .transpose()?
                .unwrap_or(5_000);
            let actor_id = args.get(1).cloned().unwrap_or_else(|| "cli".into());
            Ok(Request::AcquireLease {
                device_id: device(),
                ttl_ms,
                actor_id,
            })
        }
        "release" => Ok(Request::ReleaseLease {
            device_id: device(),
            lease_id: number(args.first().ok_or("release needs lease_id")?, "lease_id")?,
            fence: number(args.get(1).ok_or("release needs fence")?, "fence")?,
            session_id: number(args.get(2).ok_or("release needs session_id")?, "session_id")?,
        }),
        "takeover" => Ok(Request::TakeOver {
            device_id: device(),
        }),
        "release-human" => Ok(Request::ReleaseHuman {
            device_id: device(),
        }),
        "pause" => Ok(Request::Pause {
            device_id: device(),
        }),
        "resume" => Ok(Request::Resume {
            device_id: device(),
        }),
        "reconnect" => Ok(Request::Reconnect {
            device_id: device(),
        }),
        "tap" => Ok(Request::Execute {
            device_id: device(),
            lease_id: number(args.first().ok_or("tap needs lease_id")?, "lease_id")?,
            fence: number(args.get(1).ok_or("tap needs fence")?, "fence")?,
            session_id: number(args.get(2).ok_or("tap needs session_id")?, "session_id")?,
            action: Action::Tap {
                x: number(args.get(3).ok_or("tap needs x")?, "x")?,
                y: number(args.get(4).ok_or("tap needs y")?, "y")?,
            },
            timeout_ms: timeout(args, 5)?,
        }),
        "swipe" => Ok(Request::Execute {
            device_id: device(),
            lease_id: number(args.first().ok_or("swipe needs lease_id")?, "lease_id")?,
            fence: number(args.get(1).ok_or("swipe needs fence")?, "fence")?,
            session_id: number(args.get(2).ok_or("swipe needs session_id")?, "session_id")?,
            action: Action::Swipe {
                x1: number(args.get(3).ok_or("swipe needs x1")?, "x1")?,
                y1: number(args.get(4).ok_or("swipe needs y1")?, "y1")?,
                x2: number(args.get(5).ok_or("swipe needs x2")?, "x2")?,
                y2: number(args.get(6).ok_or("swipe needs y2")?, "y2")?,
            },
            timeout_ms: timeout(args, 7)?,
        }),
        "input-text" => Ok(Request::Execute {
            device_id: device(),
            lease_id: number(args.first().ok_or("input-text needs lease_id")?, "lease_id")?,
            fence: number(args.get(1).ok_or("input-text needs fence")?, "fence")?,
            session_id: number(
                args.get(2).ok_or("input-text needs session_id")?,
                "session_id",
            )?,
            action: Action::InputText {
                text: text_from_stdin()?,
            },
            timeout_ms: timeout(args, 3)?,
        }),
        "press-key" => Ok(Request::Execute {
            device_id: device(),
            lease_id: number(args.first().ok_or("press-key needs lease_id")?, "lease_id")?,
            fence: number(args.get(1).ok_or("press-key needs fence")?, "fence")?,
            session_id: number(
                args.get(2).ok_or("press-key needs session_id")?,
                "session_id",
            )?,
            action: Action::PressKey {
                key: args.get(3).ok_or("press-key needs key")?.clone(),
            },
            timeout_ms: timeout(args, 4)?,
        }),
        "human-tap" => Ok(Request::HumanInput {
            device_id: device(),
            action: Action::Tap {
                x: number(args.first().ok_or("human-tap needs x")?, "x")?,
                y: number(args.get(1).ok_or("human-tap needs y")?, "y")?,
            },
            timeout_ms: timeout(args, 2)?,
        }),
        "human-swipe" => Ok(Request::HumanInput {
            device_id: device(),
            action: Action::Swipe {
                x1: number(args.first().ok_or("human-swipe needs x1")?, "x1")?,
                y1: number(args.get(1).ok_or("human-swipe needs y1")?, "y1")?,
                x2: number(args.get(2).ok_or("human-swipe needs x2")?, "x2")?,
                y2: number(args.get(3).ok_or("human-swipe needs y2")?, "y2")?,
            },
            timeout_ms: timeout(args, 4)?,
        }),
        "human-text" => Ok(Request::HumanInput {
            device_id: device(),
            action: Action::InputText {
                text: text_from_stdin()?,
            },
            timeout_ms: timeout(args, 0)?,
        }),
        "human-key" => Ok(Request::HumanInput {
            device_id: device(),
            action: Action::PressKey {
                key: args.first().ok_or("human-key needs key")?.clone(),
            },
            timeout_ms: timeout(args, 1)?,
        }),
        _ => Err(format!("unknown command: {command}")),
    }
}

fn address(args: &[String]) -> Result<SocketAddr, String> {
    if let Some(index) = args.iter().position(|arg| arg == "--addr") {
        let value = args.get(index + 1).ok_or("--addr needs a value")?;
        return value
            .parse()
            .map_err(|_| format!("invalid address: {value}"));
    }
    match env::var("MGO_DAEMON_ADDR") {
        Ok(value) => value
            .parse()
            .map_err(|_| format!("invalid MGO_DAEMON_ADDR: {value}")),
        Err(_) => "127.0.0.1:8787"
            .parse()
            .map_err(|_| "invalid default address".into()),
    }
}

fn main() {
    let mut args: Vec<String> = env::args().skip(1).collect();
    // The Phase 1 surface is additive and opt-in. Dispatch it before the
    // legacy address/command parser so legacy behaviour stays unchanged.
    if args.first().map(String::as_str) == Some("phase1") {
        process::exit(phase1::run(&args[1..]));
    }
    if args.first().map(String::as_str) == Some("desktop") {
        process::exit(desktop::run(&args[1..]));
    }
    if args.iter().any(|arg| arg == "--help" || arg == "-h") {
        println!("{USAGE}");
        return;
    }
    let addr = match address(&args) {
        Ok(addr) => addr,
        Err(error) => {
            eprintln!("{error}\n{USAGE}");
            process::exit(2);
        }
    };
    if let Some(index) = args.iter().position(|arg| arg == "--addr") {
        args.drain(index..=index + 1);
    }
    let Some((command, command_args)) = args.split_first() else {
        eprintln!("{USAGE}");
        process::exit(2);
    };
    let req = match request(command, command_args) {
        Ok(req) => req,
        Err(error) => {
            eprintln!("{error}\n{USAGE}");
            process::exit(2);
        }
    };
    let response = match DaemonClient::new(addr).request(&req) {
        Ok(response) => response,
        Err(error) => {
            println!(
                "{}",
                json!({"ok":false,"data":{"error":{"code":"daemon_transport"}}})
            );
            eprintln!("{error}");
            process::exit(3);
        }
    };
    let ok = response.ok;
    println!("{}", serde_json::to_string(&response).unwrap());
    if !ok {
        process::exit(1);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cli_builds_session_aware_requests() {
        let args = vec!["1".into(), "2".into(), "3".into(), "10".into(), "20".into()];
        assert!(matches!(
            request("tap", &args).unwrap(),
            Request::Execute {
                lease_id: 1,
                fence: 2,
                session_id: 3,
                ..
            }
        ));
    }

    #[test]
    fn cli_rejects_malformed_numbers() {
        let args = vec!["no".into()];
        assert!(request("acquire", &args).is_err());
    }
}
