#!/usr/bin/env python3
"""Genuine non-mock real-hardware D10 (Android -> macOS) verifier.

Runs a real cross-compiled static `aarch64` `mgo daemon` physically ON the connected
Android phone and an ephemeral non-mock `mgo daemon` + isolated floating Cocoa scratch
window (`macos-scratch-window.swift`) on this unlocked Mac.

Verifies end-to-end from the physical Android phone to this Mac:
  1. Honest Wi-Fi LAN reachability probe (falls back to `adb reverse` USB TCP tunnel
     if the phone and Mac are on isolated Wi-Fi subnets/VLANs, reporting exact transport).
  2. 6-digit X25519 mutual-consent pairing -> `PairedUnauth` (`pairing != authorization`).
  3. 4-channel `PairedUnauth` fail-closed (observe, mirror WS, remote action, remote audit).
  4. Explicit Mac authorization -> ChaCha20-Poly1305 AEAD encrypted live mirror + observe +
     remote Tap (with operation_id dedup replay) + remote Text strictly inside the isolated
     floating Cocoa scratch window (verifying genuine native Cocoa receipts!).
  5. 0ms Mac human preemption -> immediate `409 HUMAN_CONTROL_ACTIVE` on Android.
  6. 0ms Mac peer revocation -> active AEAD mirror WS closes immediately + subsequent
     Android action & remote audit rejected with `403 PEER_REVOKED`.
  7. Complete redacted JSONL audit on both nodes + clean SIGTERM teardown.
"""

import http.server
import json
import os
import socket
import subprocess
import sys
import tempfile
import threading
import time
import urllib.error
import urllib.request

SCRIPT_DIR = os.path.dirname(os.path.abspath(__file__))
SCRATCH_SWIFT = os.path.join(SCRIPT_DIR, "macos-scratch-window.swift")
MGO_BIN = os.environ.get("MGO_BIN", "./target/debug/mgo")
ANDROID_MGO_BIN = os.environ.get(
    "ANDROID_MGO_BIN", "./target/aarch64-unknown-linux-musl/release/mgo"
)
ANDROID_VERIFIER_BIN = os.environ.get(
    "ANDROID_VERIFIER_BIN",
    "./target/aarch64-unknown-linux-musl/release/examples/verify_android_ondevice",
)
ADB_BIN = os.environ.get(
    "ADB_BIN", "/Users/zhanping/Library/Android/sdk/platform-tools/adb"
)
ANDROID_SERIAL = os.environ.get("MGO_ANDROID_SERIAL", "DEEILVH6XOHQH6FM")
MAC_DAEMON_PORT = int(os.environ.get("MGO_D10_MAC_DAEMON_PORT", "17351"))
MAC_PEER_PORT = int(os.environ.get("MGO_D10_MAC_PEER_PORT", "17352"))
COORD_PORT = int(os.environ.get("MGO_D10_COORD_PORT", "17355"))
ANDROID_DAEMON_PORT = int(os.environ.get("MGO_D10_ANDROID_DAEMON_PORT", "17350"))
MAC_NODE_NAME = os.environ.get("MGO_D10_MAC_NODE_NAME", "Mac-D10-Target")


def detect_lan_ipv4() -> str:
    try:
        out = subprocess.check_output(
            ["ipconfig", "getifaddr", "en0"], text=True, timeout=3
        ).strip()
        if out:
            return out
    except Exception:
        pass
    return "127.0.0.1"


def check_mac_unlocked() -> dict:
    swift_code = (
        "import Quartz; import Foundation; "
        "let d = CGSessionCopyCurrentDictionary() as? [String: Any] ?? [:]; "
        "let locked = (d[\"CGSSessionScreenIsLocked\"] as? Int) ?? 0; "
        "let onConsole = (d[\"kCGSSessionOnConsoleKey\"] as? Int) ?? 0; "
        "print(\"{\\\"locked\\\": \\(locked), \\\"on_console\\\": \\(onConsole)}\")"
    )
    out = subprocess.check_output(["swift", "-e", swift_code], text=True, timeout=15).strip()
    return json.loads(out)


def adb(*args: str, check: bool = True, timeout: int = 30) -> subprocess.CompletedProcess:
    cmd = [ADB_BIN, "-s", ANDROID_SERIAL, *args]
    res = subprocess.run(cmd, capture_output=True, text=True, timeout=timeout)
    if check and res.returncode != 0:
        raise RuntimeError(
            f"adb failed ({res.returncode}): {cmd}\nstdout={res.stdout}\nstderr={res.stderr}"
        )
    return res


def http_json(method: str, url: str, body=None):
    data = None if body is None else json.dumps(body).encode("utf-8")
    req = urllib.request.Request(
        url,
        data=data,
        method=method,
        headers={"Content-Type": "application/json"} if data is not None else {},
    )
    try:
        with urllib.request.urlopen(req, timeout=15) as resp:
            return resp.status, json.loads(resp.read().decode("utf-8"))
    except urllib.error.HTTPError as e:
        raw = e.read().decode("utf-8")
        try:
            return e.code, json.loads(raw)
        except Exception:
            return e.code, {"raw": raw}


def main() -> int:
    if sys.platform != "darwin":
        print("ERROR: verify-android-d10-to-mac.py requires macOS", file=sys.stderr)
        return 1

    session_lock = check_mac_unlocked()
    mac_locked = session_lock.get("locked", 0) != 0

    mac_lan_ip = detect_lan_ipv4()
    mac_admin_url = f"http://127.0.0.1:{MAC_DAEMON_PORT}"
    android_wlan_ip = (
        adb(
            "shell",
            "ip -4 addr show wlan0 | awk '/inet /{print $2}' | head -n 1",
            check=False,
        )
        .stdout.strip()
    )

    mac_daemon_proc = None
    scratch_proc = None
    coord_server = None
    android_daemon_pid = None
    used_adb_reverse = False
    mac_local_sid = {"id": None}
    phase_log = []

    with tempfile.TemporaryDirectory(prefix="mgo-d10-verify-") as tmpdir:
        scratch_bin = os.path.join(tmpdir, "mgo-scratch-window")
        mac_audit_jsonl = os.path.join(tmpdir, "mac-d10-audit.jsonl")
        android_audit_jsonl = "/data/local/tmp/mgo-d10-android-audit.jsonl"

        comp = subprocess.run(
            ["swiftc", "-O", SCRATCH_SWIFT, "-o", scratch_bin],
            capture_output=True,
            text=True,
            timeout=30,
        )
        if comp.returncode != 0:
            raise RuntimeError(f"swiftc failed:\n{comp.stderr}")

        try:
            # 1. Start ephemeral non-mock Mac daemon
            mac_daemon_proc = subprocess.Popen(
                [
                    MGO_BIN,
                    "daemon",
                    "--bind",
                    f"127.0.0.1:{MAC_DAEMON_PORT}",
                    "--peer-bind",
                    f"0.0.0.0:{MAC_PEER_PORT}",
                    "--node-name",
                    MAC_NODE_NAME,
                    "--audit-path",
                    mac_audit_jsonl,
                ],
                stdout=subprocess.DEVNULL,
                stderr=subprocess.DEVNULL,
            )
            for _ in range(50):
                try:
                    code, health = http_json("GET", f"{mac_admin_url}/api/v2/health")
                    if code == 200 and health.get("status") == "ok":
                        break
                except Exception:
                    time.sleep(0.1)
            else:
                raise RuntimeError("ephemeral Mac mgo daemon failed to start")
            assert health["node"]["is_mock"] is False
            mac_node_id = health["node"]["node_id"]

            # 2. Spawn isolated floating Cocoa scratch window
            scratch_proc = subprocess.Popen(
                [scratch_bin, "--rect", "120,120,420,260", "--timeout", "120"],
                stdin=subprocess.PIPE,
                stdout=subprocess.PIPE,
                stderr=subprocess.DEVNULL,
                text=True,
            )
            assert scratch_proc.stdin is not None and scratch_proc.stdout is not None
            ready = json.loads(scratch_proc.stdout.readline())
            assert ready["event"] == "ready"
            cx, cy = ready["center"]

            scratch_events = [ready]
            events_lock = threading.Lock()

            def read_scratch():
                assert scratch_proc.stdout is not None
                for line in scratch_proc.stdout:
                    line = line.strip()
                    if not line:
                        continue
                    try:
                        evt = json.loads(line)
                        with events_lock:
                            scratch_events.append(evt)
                    except Exception:
                        pass

            threading.Thread(target=read_scratch, daemon=True).start()

            # 3. Start Mac-side phase coordinator
            class CoordHandler(http.server.BaseHTTPRequestHandler):
                protocol_version = "HTTP/1.1"

                def log_message(self, format, *args):
                    pass

                def do_POST(self):
                    if self.path != "/phase":
                        self.send_response(404)
                        self.send_header("Content-Length", "0")
                        self.send_header("Connection", "close")
                        self.end_headers()
                        return
                    length = int(self.headers.get("Content-Length", "0"))
                    raw = self.rfile.read(length) if length > 0 else b"{}"
                    body = json.loads(raw.decode("utf-8"))
                    phase = body.get("phase")
                    peer_id = body.get("peer_id")

                    if phase == "authorize":
                        sc, res = http_json(
                            "POST",
                            f"{mac_admin_url}/api/v2/peer/authorize",
                            {"peer_id": peer_id, "scopes": ["observe", "control"]},
                        )
                    elif phase == "mac_human_takeover":
                        sc_open, sess = http_json(
                            "POST",
                            f"{mac_admin_url}/api/v2/sessions",
                            {"device_id": "desktop:macos-local"},
                        )
                        if sc_open not in (200, 201):
                            sc, res = sc_open, sess
                        else:
                            mac_local_sid["id"] = sess["session_id"]
                            sc, res = http_json(
                                "POST",
                                f"{mac_admin_url}/api/v2/sessions/{sess['session_id']}/human/takeover",
                                {"reason": "d10_mac_owner_preempt"},
                            )
                    elif phase == "mac_release_and_revoke":
                        rel_res = None
                        if mac_local_sid["id"]:
                            _, rel_res = http_json(
                                "POST",
                                f"{mac_admin_url}/api/v2/sessions/{mac_local_sid['id']}/human/release",
                            )
                        sc, rev_res = http_json(
                            "POST",
                            f"{mac_admin_url}/api/v2/peer/revoke",
                            {"peer_id": peer_id},
                        )
                        res = {"release": rel_res, "revoke": rev_res}
                    else:
                        sc, res = 400, {"error": f"unknown phase {phase}"}

                    phase_log.append(
                        {"phase": phase, "http": sc, "ts_ms": int(time.time() * 1000)}
                    )
                    out = json.dumps(res).encode("utf-8")
                    self.send_response(sc)
                    self.send_header("Content-Type", "application/json")
                    self.send_header("Content-Length", str(len(out)))
                    self.send_header("Connection", "close")
                    self.end_headers()
                    self.wfile.write(out)

            coord_server = http.server.ThreadingHTTPServer(
                ("0.0.0.0", COORD_PORT), CoordHandler
            )
            threading.Thread(target=coord_server.serve_forever, daemon=True).start()

            # 4. Probe direct Wi-Fi LAN reachability from Android to Mac; fallback to adb reverse if isolated
            lan_ping = adb(
                "shell", f"ping -c 1 -W 2 {mac_lan_ip} >/dev/null 2>&1 && echo OK || echo FAIL",
                check=False,
            ).stdout.strip()
            if lan_ping == "OK":
                transport_mode = "wifi_lan_ipv4"
                mac_peer_url_from_android = f"http://{mac_lan_ip}:{MAC_PEER_PORT}"
                coord_url_from_android = f"http://{mac_lan_ip}:{COORD_PORT}"
            else:
                transport_mode = "adb_reverse_usb_tcp"
                adb("reverse", f"tcp:{MAC_PEER_PORT}", f"tcp:{MAC_PEER_PORT}")
                adb("reverse", f"tcp:{COORD_PORT}", f"tcp:{COORD_PORT}")
                used_adb_reverse = True
                mac_peer_url_from_android = f"http://127.0.0.1:{MAC_PEER_PORT}"
                coord_url_from_android = f"http://127.0.0.1:{COORD_PORT}"

            # 5. Ensure static aarch64 binaries are present on device & start real mgo daemon ON the OPPO phone
            pushed_binaries = False
            has_bins = adb(
                "shell",
                "test -x /data/local/tmp/mgo && test -x /data/local/tmp/verify_android_ondevice && echo YES || echo NO",
                check=False,
            ).stdout.strip()
            if has_bins != "YES":
                if not (os.path.isfile(ANDROID_MGO_BIN) and os.path.isfile(ANDROID_VERIFIER_BIN)):
                    raise RuntimeError(
                        "Cross-compiled Android binaries not found locally; build with:\n"
                        "  RUST_LLD=\"$(rustc --print sysroot)/lib/rustlib/aarch64-apple-darwin/bin/rust-lld\"\n"
                        "  CARGO_TARGET_AARCH64_UNKNOWN_LINUX_MUSL_LINKER=\"$RUST_LLD\" "
                        "cargo build --release --target aarch64-unknown-linux-musl -p mgo-cli --bin mgo --example verify_android_ondevice"
                    )
                adb("push", ANDROID_MGO_BIN, "/data/local/tmp/mgo")
                adb("push", ANDROID_VERIFIER_BIN, "/data/local/tmp/verify_android_ondevice")
                adb("shell", "chmod +x /data/local/tmp/mgo /data/local/tmp/verify_android_ondevice")
                pushed_binaries = True

            adb("shell", f"rm -f {android_audit_jsonl} /data/local/tmp/mgo-d10-daemon.log")
            start_cmd = (
                f"nohup /data/local/tmp/mgo daemon "
                f"--bind 127.0.0.1:{ANDROID_DAEMON_PORT} "
                f"--node-name Oppo-PDYM20-D10 "
                f"--audit-path {android_audit_jsonl} "
                f">/data/local/tmp/mgo-d10-daemon.log 2>&1 </dev/null & echo $!"
            )
            android_daemon_pid = adb("shell", start_cmd).stdout.strip().splitlines()[-1].strip()

            # Wait for on-device Android daemon to become healthy & read its real node_id
            android_node_id = None
            for _ in range(40):
                probe = adb(
                    "shell",
                    f"/data/local/tmp/mgo --daemon-url http://127.0.0.1:{ANDROID_DAEMON_PORT} --json devices",
                    check=False,
                )
                if probe.returncode == 0 and probe.stdout.strip():
                    try:
                        parsed = json.loads(probe.stdout)
                        android_node_id = parsed["node"]["node_id"]
                        assert parsed["node"]["is_mock"] is False
                        break
                    except Exception:
                        pass
                time.sleep(0.15)
            if not android_node_id:
                dlog = adb("shell", "cat /data/local/tmp/mgo-d10-daemon.log", check=False).stdout
                raise RuntimeError(f"on-device Android daemon failed to start:\n{dlog}")

            # 6. Initiate 6-digit X25519 mutual-consent pairing challenge on Mac using Android's real node_id
            code, ch = http_json(
                "POST",
                f"{mac_admin_url}/api/v2/peer/pair/init",
                {
                    "peer_id": android_node_id,
                    "peer_name": "OPPO PDYM20 Android 12",
                    "base_url": "http://127.0.0.1:0",
                    "platform": "android",
                },
            )
            if code not in (200, 201):
                raise RuntimeError(f"pair/init failed ({code}): {ch}")

            # 7. Execute native on-device D10 verifier directly ON the OPPO Android phone
            verify_cmd = (
                f"/data/local/tmp/verify_android_ondevice --mode d10 "
                f"--daemon-url http://127.0.0.1:{ANDROID_DAEMON_PORT} "
                f"--mac-peer-url {mac_peer_url_from_android} "
                f"--coord-url {coord_url_from_android} "
                f"--mac-node-id {mac_node_id} "
                f"--mac-node-name {MAC_NODE_NAME} "
                f"--android-node-id {android_node_id} "
                f"--pairing-id {ch['pairing_id']} "
                f"--pairing-code {ch['pairing_code']} "
                f"--mac-x25519-pub {ch['ephemeral_x25519_pubkey_hex']} "
                f"--scratch-cx {cx} "
                f"--scratch-cy {cy} "
                f"--audit-path {android_audit_jsonl}"
            )
            vproc = adb("shell", verify_cmd, check=False, timeout=120)
            stdout = vproc.stdout or ""
            stderr = vproc.stderr or ""
            android_result = None
            if (
                "MGO_ANDROID_VERIFY_JSON_BEGIN" in stdout
                and "MGO_ANDROID_VERIFY_JSON_END" in stdout
            ):
                body = (
                    stdout.split("MGO_ANDROID_VERIFY_JSON_BEGIN", 1)[1]
                    .split("MGO_ANDROID_VERIFY_JSON_END", 1)[0]
                    .strip()
                )
                android_result = json.loads(body)

            time.sleep(0.25)
            with events_lock:
                evs = list(scratch_events)
            mouse_downs = [e for e in evs if e.get("event") == "mouse_down"]
            key_downs = [e for e in evs if e.get("event") == "key_down"]
            final_text = key_downs[-1]["accumulated_text"] if key_downs else ""

            # Inspect Mac-side JSONL audit
            _, mac_audit = http_json("GET", f"{mac_admin_url}/api/v2/audit?limit=200")
            mac_jsonl_lines = 0
            mac_jsonl_redacted = True
            if os.path.exists(mac_audit_jsonl):
                with open(mac_audit_jsonl, "r", encoding="utf-8") as f:
                    raw_jsonl = f.read()
                mac_jsonl_lines = len([l for l in raw_jsonl.splitlines() if l.strip()])
                mac_jsonl_redacted = ("mgo-d10-android" not in raw_jsonl) and (
                    "iVBORw0KGgo" not in raw_jsonl
                )

            scratch_verified = len(mouse_downs) >= 1 and any(
                "mgo-d10-android" in e.get("accumulated_text", "") for e in key_downs
            )
            unlock_independent_passed = bool(
                android_result
                and android_result.get("pairing", {}).get("remote_state_after_pair") == "paired_unauth"
                and android_result.get("paired_unauth_fail_closed", {}).get("observe_http") == 403
                and android_result.get("paired_unauth_fail_closed", {}).get("mirror_ws", {}).get("closed_without_frames") is True
                and android_result.get("paired_unauth_fail_closed", {}).get("action_http") == 403
                and android_result.get("paired_unauth_fail_closed", {}).get("audit_http") == 403
                and android_result.get("authorized_mirror_ws", {}).get("init_received") is True
                and (android_result.get("authorized_mirror_ws", {}).get("frames_received") or 0) >= 2
                and android_result.get("authorized_observe", {}).get("http") == 200
                and android_result.get("remote_tap", {}).get("http") == 200
                and android_result.get("remote_tap", {}).get("replay_deduplicated") is True
                and android_result.get("remote_text", {}).get("http") == 200
                and android_result.get("remote_audit", {}).get("http") == 200
                and android_result.get("remote_audit", {}).get("redacted_free_text") is True
                and android_result.get("mac_human_preemption", {}).get("http") == 409
                and android_result.get("mac_human_preemption", {}).get("code") == "HUMAN_CONTROL_ACTIVE"
                and android_result.get("peer_revocation", {}).get("active_stream_terminated") is True
                and android_result.get("peer_revocation", {}).get("post_revoke_action_http") == 403
                and android_result.get("peer_revocation", {}).get("post_revoke_action_code") == "PEER_REVOKED"
                and android_result.get("peer_revocation", {}).get("post_revoke_audit_http") == 403
                and android_result.get("peer_revocation", {}).get("post_revoke_audit_code") == "PEER_REVOKED"
                and android_result.get("android_audit", {}).get("coverage_complete") is True
                and android_result.get("android_audit", {}).get("jsonl_redacted") is True
                and mac_audit.get("coverage_complete") is True
                and mac_jsonl_redacted
            )
            overall_passed = bool(
                not mac_locked
                and vproc.returncode == 0
                and android_result
                and android_result.get("passed") is True
                and scratch_verified
                and unlock_independent_passed
            )

            summary = {
                "passed": overall_passed,
                "unlock_independent_passed": unlock_independent_passed,
                "is_mock": False,
                "mac_session_lock": session_lock,
                "transport": {
                    "mode": transport_mode,
                    "mac_en0_ipv4": mac_lan_ip,
                    "android_wlan0_ipv4": android_wlan_ip,
                    "wifi_lan_ping": lan_ping,
                    "mac_peer_url_from_android": mac_peer_url_from_android,
                },
                "mac_node_id": mac_node_id,
                "android_node_id": android_node_id,
                "ondevice_exit_code": vproc.returncode,
                "phases_executed": phase_log,
                "android_result": android_result,
                "scratch_window": {
                    "cg_rect": ready["cg_rect"],
                    "center": ready["center"],
                    "mouse_down_count": len(mouse_downs),
                    "mouse_down_points": [[e["cg_x"], e["cg_y"]] for e in mouse_downs],
                    "key_down_count": len(key_downs),
                    "received_text": final_text,
                    "verified": scratch_verified,
                },
                "mac_audit": {
                    "total_entries": mac_audit.get("total_entries"),
                    "coverage_complete": mac_audit.get("coverage_complete"),
                    "gaps": mac_audit.get("gaps"),
                    "jsonl_lines": mac_jsonl_lines,
                    "jsonl_redacted": mac_jsonl_redacted,
                    "all_is_mock_false": all(
                        not e.get("is_mock", True) for e in mac_audit.get("entries", [])
                    ),
                },
            }
            if android_result is None:
                summary["raw_stdout"] = stdout[-2000:]
                summary["raw_stderr"] = stderr[-2000:]
            print(json.dumps(summary, indent=2))
            return 0 if overall_passed else 1
        finally:
            if android_daemon_pid:
                adb("shell", f"kill -TERM {android_daemon_pid} 2>/dev/null || true", check=False)
                time.sleep(0.3)
                adb("shell", f"kill -KILL {android_daemon_pid} 2>/dev/null || true", check=False)
            adb("shell", "rm -f /data/local/tmp/mgo-d10-android-audit.jsonl /data/local/tmp/mgo-d10-daemon.log", check=False)
            if locals().get("pushed_binaries"):
                adb("shell", "rm -f /data/local/tmp/mgo /data/local/tmp/verify_android_ondevice", check=False)
            if used_adb_reverse:
                adb("reverse", "--remove", f"tcp:{MAC_PEER_PORT}", check=False)
                adb("reverse", "--remove", f"tcp:{COORD_PORT}", check=False)
            if coord_server is not None:
                try:
                    coord_server.shutdown()
                    coord_server.server_close()
                except Exception:
                    pass
            if scratch_proc is not None:
                try:
                    if scratch_proc.stdin:
                        scratch_proc.stdin.write("quit\n")
                        scratch_proc.stdin.flush()
                        scratch_proc.stdin.close()
                    scratch_proc.wait(timeout=3)
                except Exception:
                    scratch_proc.kill()
            if mac_daemon_proc is not None:
                try:
                    mac_daemon_proc.terminate()
                    mac_daemon_proc.wait(timeout=5)
                except Exception:
                    mac_daemon_proc.kill()


if __name__ == "__main__":
    raise SystemExit(main())
