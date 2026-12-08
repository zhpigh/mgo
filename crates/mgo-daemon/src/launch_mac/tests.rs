//! Parent/child test exercises the same inherited-socket OS credential check.
//! Generated fake executable is the ONLY ADB path allowed by the test broker.
use super::*;
use std::{
    env, fs,
    io::BufRead,
    os::{fd::OwnedFd, unix::fs::PermissionsExt},
    path::PathBuf,
    process::{Command, Stdio},
    time::{SystemTime, UNIX_EPOCH},
};
pub(super) const CHILD: &str = "MGO_UNIT_LAUNCH_CASE";
const FAKE: &str = r#"#!/bin/sh
set -eu
d=${0%/*}
test "$1" = -H && test "$2" = 127.0.0.1 && test "$3" = -P && test "$4" = 5037 || exit 9
shift 4
case "$1" in
devices) test "$#" = 2 && test "$2" = -l || exit 9
  printf 'List of devices attached\n'
  if test -f "$d/unauthorized"; then printf 'FIXTURE unauthorized usb:1-2 transport_id:7\n'; else printf 'FIXTURE device usb:1-2 transport_id:7\n'; fi;;
-t) test "$2" = 7 || exit 9
  if test "$3" = exec-out; then
    test "$#" = 5 && test "$4" = screencap && test "$5" = -p || exit 9
    printf '\211PNG\r\n\032\n\000\000\000\015IHDR\000\000\000\001\000\000\000\001'
    exit 0
  fi
  test "$3" = shell || exit 9
  shift 3
  if test "$1" = cmd; then
    test "$#" = 12 && test "$2" = package && test "$3" = query-activities && test "$4" = --components && test "$5" = --user && test "$6" = 0 && test "$7" = -a && test "$8" = android.intent.action.MAIN && test "$9" = -c && test "${10}" = android.intent.category.LAUNCHER && test "${11}" = -p && test "${12}" = org.example.synthetic || exit 9
    if test -f "$d/foreign"; then printf 'org.other/.Main\n'; elif test -f "$d/multiple"; then printf 'org.example.synthetic/.Main\norg.example.synthetic/.Other\n'; else printf 'org.example.synthetic/.Main\n'; fi
  elif test "$1" = am && test "$2" = get-current-user && test "$#" = 2; then printf '0\n'
  elif test "$1" = am && test "$2" = start; then
    test "$#" = 11 && test "$3" = -W && test "$4" = --user && test "$5" = 0 && test "$6" = -a && test "$7" = android.intent.action.MAIN && test "$8" = -c && test "$9" = android.intent.category.LAUNCHER && test "${10}" = -n && test "${11}" = org.example.synthetic/.Main || exit 9
    printf 'start\n' >> "$d/starts"
    if test -f "$d/after-start" || test -f "$d/after-unknown"; then
      n=0; while ! test -f "$d/stop-sent"; do n=$((n+1)); test "$n" -lt 150 || exit 9; sleep 0.02; done
    fi
    if test -f "$d/unknown" || test -f "$d/after-unknown"; then printf 'Starting: Intent { }\n'; else printf 'Status: ok\nActivity: org.example.synthetic/.Main\nComplete\n'; fi
  elif test "$1" = 'input tap 1 1' && test "$#" = 1; then
    printf '%s\n' "$1" >> "$d/inputs"
  elif test "$1" = exec-out; then
    test "$#" = 2 && test "$1" = screencap && test "$2" = -p || exit 9
    printf '\211PNG\r\n\032\n\000\000\000\015IHDR\000\000\000\001\000\000\000\001'
  else exit 9; fi;;
*) exit 9;;
esac
"#;

pub(super) fn case(name: &str) -> bool {
    env::var(CHILD).as_deref() == Ok(name)
}
pub(super) fn presence_policy() -> Option<bool> {
    if case("no-broker") {
        None
    } else {
        Some(!case("denied"))
    }
}
pub(super) fn fixture_adb() -> Result<String, ErrorCode> {
    let path = fixture_dir().join("stub");
    let mut f = OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o700)
        .open(&path)
        .map_err(|_| DENY)?;
    f.write_all(FAKE.as_bytes()).map_err(|_| DENY)?;
    Ok(path.to_string_lossy().into_owned())
}
pub(super) fn fixture_dir() -> PathBuf {
    PathBuf::from(env::var_os("MGO_UNIT_LAUNCH_DIR").unwrap())
}
#[test]
fn guard_child() {
    if env::var_os(CHILD).is_some() {
        let _ = guard::client();
    }
}
pub(super) fn interactive_guard(peer: &mut UnixStream, binding: &[u8]) -> Result<(), ErrorCode> {
    if case("no-ui") {
        return Err(DENY);
    }
    let mut echo = binding.to_vec();
    if case("wrong-session") {
        // Keep operation, claim and epoch fields intact; corrupt only session.
        let session = echo.iter().position(|b| *b == b' ').unwrap() + 1;
        echo[session] ^= 1;
    }
    peer.write_all(&echo).map_err(|_| DENY)?;
    let mut signal = [0];
    peer.read_exact(&mut signal).map_err(|_| DENY)?;
    if signal != *b"Q" {
        return Err(DENY);
    }
    if case("takeover") || case("stop-denied") {
        return Ok(());
    }
    if case("after-start") || case("after-unknown") {
        let until = Instant::now() + Duration::from_secs(5);
        while !fixture_dir().join("starts").exists() {
            if Instant::now() >= until {
                return Err(DENY);
            }
            std::thread::sleep(Duration::from_millis(5));
        }
        return Ok(());
    }
    peer.read_exact(&mut signal).map_err(|_| DENY)?;
    Err(DENY)
}
pub(super) fn guard_sent() {
    fs::write(fixture_dir().join("stop-sent"), []).unwrap();
}

mod wire;
