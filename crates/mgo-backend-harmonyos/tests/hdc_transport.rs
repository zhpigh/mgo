//! Deterministic regressions for the real `hdc` transport.
//!
//! Every test here drives the shipping `HdcTransport` against a local fake
//! connector binary over a real child-process pipe. The fake is an executable
//! shell script selected through the injectable `FixedHdcPath` resolver; it
//! records its exact argv, so command lines can be asserted byte for byte.
//!
//! No HarmonyOS device, USB debugging session, network target, or real `hdc`
//! binary is touched. These tests prove the transport contract, not device
//! behaviour: the transport is compile-proved and deterministically tested, and
//! is not real-hardware verified.

#![cfg(unix)]

use std::{
    fs,
    os::unix::fs::PermissionsExt,
    path::PathBuf,
    sync::atomic::{AtomicU64, Ordering},
    time::{Duration, Instant},
};

use mgo_backend_harmonyos::{
    DiscoveredDevice, FixedHdcPath, HarmonyTransport, HdcTransport, ProtocolVersion,
    hdc::MAX_TEXT_BYTES,
};
use mgo_core::{Action, ControlError};

const CONNECT_KEY: &str = "harmony-key-1";
const CONNECTED_LIST: &str = "harmony-key-1 USB Connected localhost hdc\n";

const FAKE: &str = r#"#!/bin/sh
log="$0.argv"
for arg in "$@"; do
  printf '%s\036' "$arg" >> "$log"
done
printf '\n' >> "$log"

if [ -f "$0.exit" ]; then
  exit "$(cat "$0.exit")"
fi
if [ -f "$0.sleep" ]; then
  sleep "$(cat "$0.sleep")"
fi
if [ -f "$0.fail" ]; then
  printf '[Fail]injected connector failure\n'
  exit 0
fi
if [ -f "$0.flood" ]; then
  while :; do printf 'flood\n'; done
fi

cmd="$1"
if [ "$1" = "-t" ]; then
  shift 2
  cmd="$1"
fi

case "$cmd" in
  list)
    if [ -f "$0.devices" ]; then cat "$0.devices"; else printf '[Empty]\n'; fi
    ;;
  tconn)
    if [ "$3" = "-remove" ]; then printf 'Disconnect OK\n'; else printf 'Connect OK\n'; fi
    ;;
  shell)
    shift
    script="$*"
    case "$script" in
      "param get const.ohos.apiversion")
        if [ -f "$0.api" ]; then cat "$0.api"; else printf '17\n'; fi
        ;;
      "snapshot_display -f "*)
        printf 'success: snapshot display 0\n'
        ;;
      "rm -f "*)
        :
        ;;
      "uinput "*)
        :
        ;;
      *)
        printf '[Fail]unknown shell command\n'
        ;;
    esac
    ;;
  file)
    if [ -f "$0.payload" ]; then cat "$0.payload" > "$4"; else printf '\377\330\377\331' > "$4"; fi
    printf 'FileTransfer finish\n'
    ;;
  *)
    printf '[Fail]unknown command\n'
    ;;
esac
"#;

static NEXT_FAKE: AtomicU64 = AtomicU64::new(0);

struct FakeHdc {
    dir: PathBuf,
}

impl FakeHdc {
    fn new() -> Self {
        let id = NEXT_FAKE.fetch_add(1, Ordering::SeqCst);
        let dir = std::env::temp_dir().join(format!("mgo-fake-hdc-{}-{id}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(dir.join("tmp")).unwrap();
        let script = dir.join("hdc");
        fs::write(&script, FAKE).unwrap();
        let mut permissions = fs::metadata(&script).unwrap().permissions();
        permissions.set_mode(0o755);
        fs::set_permissions(&script, permissions).unwrap();
        Self { dir }
    }

    fn path(&self) -> PathBuf {
        self.dir.join("hdc")
    }

    fn sidecar(&self, suffix: &str) -> PathBuf {
        PathBuf::from(format!("{}.{suffix}", self.path().display()))
    }

    fn set_devices(&self, text: &str) {
        fs::write(self.sidecar("devices"), text).unwrap();
    }

    fn set_api(&self, text: &str) {
        fs::write(self.sidecar("api"), text).unwrap();
    }

    fn set_payload(&self, bytes: &[u8]) {
        fs::write(self.sidecar("payload"), bytes).unwrap();
    }

    fn set_exit(&self, code: i32) {
        fs::write(self.sidecar("exit"), code.to_string()).unwrap();
    }

    fn set_fail_marker(&self) {
        fs::write(self.sidecar("fail"), b"").unwrap();
    }

    fn set_sleep(&self, seconds: u32) {
        fs::write(self.sidecar("sleep"), seconds.to_string()).unwrap();
    }

    fn set_flood(&self) {
        fs::write(self.sidecar("flood"), b"").unwrap();
    }

    fn clear_log(&self) {
        let _ = fs::remove_file(self.sidecar("argv"));
    }

    /// Exact argv for every child process, in order.
    fn records(&self) -> Vec<Vec<String>> {
        let Ok(text) = fs::read_to_string(self.sidecar("argv")) else {
            return Vec::new();
        };
        text.lines()
            .filter(|line| !line.is_empty())
            .map(|line| {
                let mut args: Vec<String> = line.split('\u{1e}').map(str::to_string).collect();
                if args.last().is_some_and(|last| last.is_empty()) {
                    args.pop();
                }
                args
            })
            .collect()
    }

    fn temp_root(&self) -> PathBuf {
        self.dir.join("tmp")
    }
}

impl Drop for FakeHdc {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.dir);
    }
}

fn transport_for(fake: &FakeHdc) -> HdcTransport<FixedHdcPath> {
    HdcTransport::new(FixedHdcPath::new(fake.path())).with_temp_root(fake.temp_root())
}

fn ready(fake: &FakeHdc) -> HdcTransport<FixedHdcPath> {
    fake.set_devices(CONNECTED_LIST);
    fake.set_api("17\n");
    let mut transport = transport_for(fake);
    let device = transport
        .discover(Duration::from_secs(2))
        .unwrap()
        .remove(0);
    transport.connect(&device, Duration::from_secs(2)).unwrap();
    fake.clear_log();
    transport
}

fn args(values: &[&str]) -> Vec<String> {
    values.iter().map(|value| value.to_string()).collect()
}

#[test]
fn discovery_parses_the_documented_target_list_and_hides_connect_keys() {
    let fake = FakeHdc::new();
    fake.set_devices(
        "harmony-key-1 USB Connected localhost hdc\n\
10.0.0.2:5555 TCP Unauthorized localhost hdc\n",
    );
    let mut transport = transport_for(&fake);
    let devices = transport.discover(Duration::from_secs(2)).unwrap();
    assert_eq!(devices.len(), 2);
    assert_eq!(devices[0].local_id, "harmony-1");
    assert_eq!(devices[0].transport, "usb");
    assert_eq!(devices[0].display_name, "localhost");
    assert_eq!(devices[1].local_id, "harmony-2");
    assert_eq!(devices[1].transport, "tcp");
    for device in &devices {
        assert!(!device.local_id.contains("harmony-key-1"));
        assert!(!device.local_id.contains("10.0.0.2"));
    }
    assert_eq!(fake.records(), vec![args(&["list", "targets", "-v"])]);
}

#[test]
fn empty_discovery_is_empty_and_unparsable_discovery_is_an_error() {
    let fake = FakeHdc::new();
    fake.set_devices("[Empty]\n");
    let mut transport = transport_for(&fake);
    assert!(
        transport
            .discover(Duration::from_secs(2))
            .unwrap()
            .is_empty()
    );

    fake.set_devices("garbage\n");
    assert_eq!(
        transport.discover(Duration::from_secs(2)),
        Err(ControlError::BackendFailed)
    );
}

#[test]
fn connect_uses_the_documented_tcp_connect_and_api_probe_sequence() {
    let fake = FakeHdc::new();
    fake.set_devices("10.0.0.2:5555 TCP Connected localhost hdc\n");
    fake.set_api("17\n");
    let mut transport = transport_for(&fake);
    let device = transport
        .discover(Duration::from_secs(2))
        .unwrap()
        .remove(0);
    assert_eq!(
        transport.connect(&device, Duration::from_secs(2)).unwrap(),
        ProtocolVersion::CURRENT
    );
    assert_eq!(
        fake.records(),
        vec![
            args(&["list", "targets", "-v"]),
            args(&["tconn", "10.0.0.2:5555"]),
            args(&["list", "targets", "-v"]),
            args(&[
                "-t",
                "10.0.0.2:5555",
                "shell",
                "param get const.ohos.apiversion"
            ]),
        ]
    );
}

#[test]
fn connect_fails_closed_for_unauthorized_offline_and_old_devices() {
    let unauthorized = FakeHdc::new();
    unauthorized.set_devices("key USB Unauthorized\n");
    let mut transport = transport_for(&unauthorized);
    let device = transport
        .discover(Duration::from_secs(2))
        .unwrap()
        .remove(0);
    assert_eq!(
        transport.connect(&device, Duration::from_secs(2)),
        Err(ControlError::BackendUnavailable)
    );

    let offline = FakeHdc::new();
    offline.set_devices("key USB Offline\n");
    let mut transport = transport_for(&offline);
    let device = transport
        .discover(Duration::from_secs(2))
        .unwrap()
        .remove(0);
    assert_eq!(
        transport.connect(&device, Duration::from_secs(2)),
        Err(ControlError::Disconnected)
    );

    let old = FakeHdc::new();
    old.set_devices("key USB Connected\n");
    old.set_api("8\n");
    let mut transport = transport_for(&old);
    let device = transport
        .discover(Duration::from_secs(2))
        .unwrap()
        .remove(0);
    assert_eq!(
        transport.connect(&device, Duration::from_secs(2)),
        Err(ControlError::BackendUnavailable)
    );
}

#[test]
fn connect_rejects_an_unknown_local_id_without_running_the_connector() {
    let fake = FakeHdc::new();
    let mut transport = transport_for(&fake);
    let device = DiscoveredDevice {
        local_id: "harmony-999".into(),
        display_name: "unknown".into(),
        transport: "usb".into(),
    };
    assert_eq!(
        transport.connect(&device, Duration::from_secs(2)),
        Err(ControlError::InvalidAction)
    );
    assert!(fake.records().is_empty());
}

#[test]
fn request_permission_reads_the_documented_authorization_state_and_never_grants() {
    let fake = FakeHdc::new();
    let mut transport = ready(&fake);
    fake.clear_log();

    fake.set_devices("harmony-key-1 USB Unauthorized\n");
    assert_eq!(
        transport.request_permission(Duration::from_secs(2)),
        Err(ControlError::BackendUnavailable)
    );

    fake.set_devices(CONNECTED_LIST);
    assert_eq!(transport.request_permission(Duration::from_secs(2)), Ok(()));
    assert_eq!(
        fake.records(),
        vec![
            args(&["list", "targets", "-v"]),
            args(&["list", "targets", "-v"]),
        ]
    );
}

#[test]
fn request_permission_before_connect_is_disconnected() {
    let fake = FakeHdc::new();
    let mut transport = transport_for(&fake);
    assert_eq!(
        transport.request_permission(Duration::from_secs(2)),
        Err(ControlError::Disconnected)
    );
    assert!(fake.records().is_empty());
}

#[test]
fn end_to_end_actions_arrive_exactly_as_sent_over_a_real_child_process() {
    let fake = FakeHdc::new();
    let mut transport = ready(&fake);

    transport
        .input(&Action::Tap { x: 3, y: 4 }, Duration::from_secs(2))
        .unwrap();
    transport
        .input(
            &Action::Swipe {
                x1: 1,
                y1: 2,
                x2: 3,
                y2: 4,
            },
            Duration::from_secs(2),
        )
        .unwrap();
    transport
        .input(
            &Action::InputText {
                text: "hello world".into(),
            },
            Duration::from_secs(2),
        )
        .unwrap();
    transport
        .input(
            &Action::PressKey {
                key: "enter".into(),
            },
            Duration::from_secs(2),
        )
        .unwrap();

    assert_eq!(
        fake.records(),
        vec![
            args(&["-t", CONNECT_KEY, "shell", "uinput -T -d 3 4 -u 3 4"]),
            args(&["-t", CONNECT_KEY, "shell", "uinput -T -m 1 2 3 4 500"]),
            args(&["-t", CONNECT_KEY, "shell", "uinput -K -t 'hello world'"]),
            args(&["-t", CONNECT_KEY, "shell", "uinput -K -d 2054 -u 2054"]),
        ]
    );
}

#[test]
fn unsupported_keys_and_oversized_text_are_refused_without_a_child_process() {
    let fake = FakeHdc::new();
    let mut transport = ready(&fake);

    assert_eq!(
        transport.input(
            &Action::PressKey {
                key: "not-a-key".into()
            },
            Duration::from_secs(2)
        ),
        Err(ControlError::InvalidAction)
    );
    assert_eq!(
        transport.input(
            &Action::InputText {
                text: "x".repeat(MAX_TEXT_BYTES + 1)
            },
            Duration::from_secs(2)
        ),
        Err(ControlError::InvalidAction)
    );
    assert!(fake.records().is_empty());
}

#[test]
fn non_zero_exit_and_fail_marker_are_errors_never_success() {
    let fake = FakeHdc::new();
    let mut transport = ready(&fake);

    fake.set_exit(7);
    assert_eq!(
        transport.input(&Action::Tap { x: 1, y: 1 }, Duration::from_secs(2)),
        Err(ControlError::BackendFailed)
    );

    let marker = FakeHdc::new();
    let mut transport = ready(&marker);
    marker.set_fail_marker();
    assert_eq!(
        transport.input(&Action::Tap { x: 1, y: 1 }, Duration::from_secs(2)),
        Err(ControlError::BackendFailed)
    );
}

#[test]
fn the_timeout_is_enforced_and_kills_the_child() {
    let fake = FakeHdc::new();
    fake.set_devices("key USB Connected\n");
    // The child sleeps far longer than the deadline. The assertion below is
    // "we returned well before the child could finish on its own", so the
    // sleep has to be much longer than the allowed elapsed time: a tight
    // margin would fail on a loaded host for reasons that have nothing to do
    // with the transport.
    fake.set_sleep(30);
    let mut transport = transport_for(&fake);
    let start = Instant::now();
    assert_eq!(
        transport.discover(Duration::from_millis(100)),
        Err(ControlError::Timeout)
    );
    assert!(start.elapsed() < Duration::from_secs(10));
}

#[test]
fn an_unbounded_child_stream_is_cut_off_at_the_output_bound() {
    let fake = FakeHdc::new();
    fake.set_devices("key USB Connected\n");
    fake.set_flood();
    let mut transport = transport_for(&fake);
    let start = Instant::now();
    // A flooding child is stopped by the bounded read (BackendFailed), not by
    // the deadline (Timeout): an unbounded read would hang until the timeout.
    // The deadline is generous on purpose. The property under test is that
    // the output bound cuts the child off, so the deadline must be far enough
    // away that it cannot be the thing that stopped it, and far enough away
    // that a loaded host does not turn this into a flaky test. It stays
    // inside the transport's own accepted range, whose maximum is 30 s.
    assert_eq!(
        transport.discover(Duration::from_secs(20)),
        Err(ControlError::BackendFailed)
    );
    assert!(start.elapsed() < Duration::from_secs(10));
}

#[test]
fn observe_uses_snapshot_recv_and_cleanup_with_a_bounded_private_capture() {
    let fake = FakeHdc::new();
    let mut transport = ready(&fake);
    let payload = [
        0xFF, 0xD8, 0xFF, 0xE0, 0x00, 0x10, b'm', b'g', b'o', 0xFF, 0xD9,
    ];
    fake.set_payload(&payload);

    let frame = transport.observe(4, 7, Duration::from_secs(2)).unwrap();
    assert_eq!(frame.generation, 4);
    assert_eq!(frame.sequence, 7);
    assert_eq!(frame.media_type, "image/jpeg");
    assert_eq!(frame.bytes, payload.to_vec());

    let remote = "/data/local/tmp/mgo-observe-4-7.jpeg";
    let local = fake
        .temp_root()
        .join(format!("mgo-harmony-observe-4-7-{}-1", std::process::id()))
        .join("frame.jpeg");
    let snapshot = format!("snapshot_display -f {remote}");
    let local_path = local.display().to_string();
    let cleanup = format!("rm -f {remote}");
    assert_eq!(
        fake.records(),
        vec![
            args(&["-t", CONNECT_KEY, "shell", snapshot.as_str()]),
            args(&[
                "-t",
                CONNECT_KEY,
                "file",
                "recv",
                remote,
                local_path.as_str()
            ]),
            args(&["-t", CONNECT_KEY, "shell", cleanup.as_str()]),
        ]
    );
    assert!(!local.exists());
    assert!(!local.parent().unwrap().exists());
}

#[test]
fn observe_rejects_a_non_jpeg_capture_and_a_non_zero_exit() {
    let fake = FakeHdc::new();
    let mut transport = ready(&fake);
    fake.set_payload(b"not a jpeg");
    assert_eq!(
        transport.observe(1, 1, Duration::from_secs(2)),
        Err(ControlError::BackendFailed)
    );

    let failing = FakeHdc::new();
    let mut transport = ready(&failing);
    failing.set_exit(3);
    assert_eq!(
        transport.observe(1, 1, Duration::from_secs(2)),
        Err(ControlError::BackendFailed)
    );
}

#[test]
fn cancel_and_confirm_refuses_when_no_device_primitive_exists() {
    let fake = FakeHdc::new();
    let mut transport = ready(&fake);
    assert_eq!(
        transport.cancel_and_confirm(9, Duration::from_secs(2)),
        Err(ControlError::BackendUnavailable)
    );
    assert!(fake.records().is_empty());
}

#[test]
fn invalid_timeouts_are_refused_before_spawning_a_child() {
    let fake = FakeHdc::new();
    let mut transport = ready(&fake);
    assert_eq!(
        transport.discover(Duration::ZERO),
        Err(ControlError::InvalidAction)
    );
    assert_eq!(
        transport.input(&Action::Tap { x: 1, y: 1 }, Duration::ZERO),
        Err(ControlError::InvalidAction)
    );
    assert!(fake.records().is_empty());
}

#[test]
fn a_missing_connector_binary_is_backend_unavailable() {
    let fake = FakeHdc::new();
    let mut transport = HdcTransport::new(FixedHdcPath::new(fake.dir.join("missing-hdc")));
    assert_eq!(
        transport.discover(Duration::from_secs(2)),
        Err(ControlError::BackendUnavailable)
    );
}

#[test]
fn tcp_close_uses_the_documented_remove_flag() {
    let fake = FakeHdc::new();
    fake.set_devices("10.0.0.2:5555 TCP Connected localhost hdc\n");
    fake.set_api("17\n");
    let mut transport = transport_for(&fake);
    let device = transport
        .discover(Duration::from_secs(2))
        .unwrap()
        .remove(0);
    transport.connect(&device, Duration::from_secs(2)).unwrap();
    fake.clear_log();
    transport.close(Duration::from_secs(2));
    assert_eq!(
        fake.records(),
        vec![args(&["tconn", "10.0.0.2:5555", "-remove"])]
    );
}
