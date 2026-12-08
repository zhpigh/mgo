//! Host binary: one native macOS mirror window over the daemon's same-session
//! phone lane.
//!
//! Usage: `mgo-mirror-window --daemon 127.0.0.1:PORT --device ID --session ID`
//!
//! The window shows frames pulled through `MirrorCarrier::next_frame` and
//! forwards window-local human gestures through `MirrorCarrier::submit_input`.
//! The daemon remains the only claim, fence and grant authority: without a
//! daemon-issued human grant the window is view-only. Only loopback daemon
//! addresses are accepted. Status lines carry no frame or free-text content.

use std::{net::SocketAddr, process::ExitCode};

use mgo_core::phase1::identity::{DeviceId, SessionId};
use mgo_mirror::{
    LoopbackRpc, MirrorCarrier, NativeMirrorSurface, SurfaceInputResult, SurfaceLifecycle,
};

const PUMP_WAIT_MS: u32 = 16;

struct Args {
    daemon: SocketAddr,
    device: DeviceId,
    session: SessionId,
}

fn parse_args(mut args: impl Iterator<Item = String>) -> Result<Args, &'static str> {
    let (mut daemon, mut device, mut session) = (None, None, None);
    while let Some(flag) = args.next() {
        let value = args.next().ok_or("missing flag value")?;
        match flag.as_str() {
            "--daemon" => {
                daemon = Some(
                    value
                        .parse::<SocketAddr>()
                        .map_err(|_| "invalid --daemon")?,
                )
            }
            "--device" => device = Some(DeviceId::new(value).map_err(|_| "invalid --device")?),
            "--session" => session = Some(SessionId::new(value).map_err(|_| "invalid --session")?),
            _ => return Err("unknown flag"),
        }
    }
    let daemon = daemon.ok_or("--daemon is required")?;
    if !daemon.ip().is_loopback() {
        return Err("--daemon must be a loopback address");
    }
    Ok(Args {
        daemon,
        device: device.ok_or("--device is required")?,
        session: session.ok_or("--session is required")?,
    })
}

fn main() -> ExitCode {
    let args = match parse_args(std::env::args().skip(1)) {
        Ok(args) => args,
        Err(reason) => {
            eprintln!("mgo-mirror-window: {reason}");
            eprintln!("usage: mgo-mirror-window --daemon 127.0.0.1:PORT --device ID --session ID");
            return ExitCode::from(2);
        }
    };
    let carrier =
        match MirrorCarrier::open(LoopbackRpc::new(args.daemon), args.device, args.session) {
            Ok(carrier) => carrier,
            Err(error) => {
                eprintln!("mgo-mirror-window: bridge_open refused: {error}");
                return ExitCode::FAILURE;
            }
        };
    if carrier.binding().grant_id.is_none() {
        eprintln!("mgo-mirror-window: no daemon human grant; window is view-only");
    }
    let mut surface = match NativeMirrorSurface::open_appkit(carrier, "MGO Phone Mirror") {
        Ok(surface) => surface,
        Err(error) => {
            eprintln!("mgo-mirror-window: {error}");
            return ExitCode::FAILURE;
        }
    };
    while surface.lifecycle() == SurfaceLifecycle::Open {
        surface.pump_events(PUMP_WAIT_MS);
        for result in surface.pump() {
            match result {
                SurfaceInputResult::Accepted(_) => eprintln!("mgo-mirror-window: input accepted"),
                SurfaceInputResult::TakeoverAccepted => {
                    eprintln!("mgo-mirror-window: human takeover accepted")
                }
                SurfaceInputResult::Rejected(error) => {
                    eprintln!("mgo-mirror-window: input refused: {error}")
                }
            }
        }
        if surface.lifecycle() == SurfaceLifecycle::Open
            && let Err(error) = surface.render_next()
        {
            eprintln!("mgo-mirror-window: frame refused: {error}");
        }
    }
    eprintln!("mgo-mirror-window: stopped: {:?}", surface.lifecycle());
    ExitCode::SUCCESS
}

#[cfg(test)]
mod tests {
    use super::parse_args;

    fn args(values: &[&str]) -> std::vec::IntoIter<String> {
        values
            .iter()
            .map(|value| (*value).to_owned())
            .collect::<Vec<_>>()
            .into_iter()
    }

    #[test]
    fn a_non_loopback_daemon_address_is_refused() {
        assert_eq!(
            parse_args(args(&[
                "--daemon",
                "192.0.2.1:8791",
                "--device",
                "device-1",
                "--session",
                "session-1",
            ]))
            .err(),
            Some("--daemon must be a loopback address")
        );
    }

    #[test]
    fn a_missing_device_or_session_is_refused() {
        assert_eq!(
            parse_args(args(&[
                "--daemon",
                "127.0.0.1:8791",
                "--session",
                "session-1"
            ]))
            .err(),
            Some("--device is required")
        );
        assert_eq!(
            parse_args(args(&[
                "--daemon",
                "127.0.0.1:8791",
                "--device",
                "device-1"
            ]))
            .err(),
            Some("--session is required")
        );
        assert_eq!(
            parse_args(args(&["--device", "device-1", "--session", "session-1"])).err(),
            Some("--daemon is required")
        );
    }

    #[test]
    fn an_unknown_flag_is_refused() {
        assert_eq!(
            parse_args(args(&[
                "--daemon",
                "127.0.0.1:8791",
                "--device",
                "device-1",
                "--session",
                "session-1",
                "--grant",
                "grant-1",
            ]))
            .err(),
            Some("unknown flag")
        );
    }

    #[test]
    fn a_loopback_daemon_with_device_and_session_is_accepted() {
        let parsed = parse_args(args(&[
            "--daemon",
            "127.0.0.1:8791",
            "--device",
            "device-1",
            "--session",
            "session-1",
        ]))
        .expect("loopback daemon with device and session");
        assert_eq!(parsed.daemon.port(), 8791);
        assert_eq!(parsed.device.as_str(), "device-1");
        assert_eq!(parsed.session.as_str(), "session-1");
    }
}
