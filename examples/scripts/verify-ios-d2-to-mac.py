#!/usr/bin/env python3
"""Genuine non-mock real-hardware D2/D13 (iPhone -> Mac) verifier.

Starts an ephemeral non-mock Mac mgo-daemon (default 127.0.0.1:17341 + peer bind 0.0.0.0:17342)
and an isolated floating Cocoa scratch window (macos-scratch-window.swift), initiates a real
6-digit X25519 mutual-consent pairing challenge, and launches MgoApp on the physically connected
iPhone 12 Pro via `xcrun devicectl device process launch --console` in `MGO_IOS_VERIFY_MODE=d2`.

Verifies end-to-end across real Wi-Fi/LAN between physical iPhone 12 Pro and Mac:
  1. Ed25519 UDP LAN multicast discovery beacon observation (honestly reported)
  2. 6-digit X25519 mutual-consent pairing -> PairedUnauth
  3. PairedUnauth fails closed across observe, live mirror WS, action, and remote audit (403)
  4. Explicit Mac authorization -> ChaCha20-Poly1305 AEAD encrypted live mirror + remote tap/text
     strictly inside the isolated floating Cocoa scratch window (with verified scratch receipts)
  5. 0ms Mac human preemption -> immediate 409 HUMAN_CONTROL_ACTIVE on iPhone
  6. 0ms Mac peer revocation -> active mirror WS stream terminates + subsequent requests PEER_REVOKED

Never touches the owner's live mgo daemon (17320), mgo-desktop, or MgoRunnerUITests (8187),
and cleanly terminates all spawned processes in `finally`.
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
CORE_DEVICE_ID = os.environ.get("MGO_IOS_COREDEVICE_ID", "0BC313A8-6B18-5A5F-AFD6-2E0EC9B83797")
IOS_BUNDLE_ID = os.environ.get("MGO_IOS_APP_BUNDLE_ID", "com.zhpigh.mgo.iosrunner.host")
DAEMON_PORT = int(os.environ.get("MGO_D2_DAEMON_PORT", "17341"))
PEER_PORT = int(os.environ.get("MGO_D2_PEER_PORT", "17342"))
COORD_PORT = int(os.environ.get("MGO_D2_COORD_PORT", "17345"))
MAC_NODE_ID = os.environ.get("MGO_D2_MAC_NODE_ID", "mac-d2-target")
MAC_NODE_NAME = os.environ.get("MGO_D2_MAC_NODE_NAME", "Mac-D2-Target")
IPHONE_NODE_ID = os.environ.get("MGO_D2_IPHONE_NODE_ID", "iphone-d2-ctrl")


def detect_lan_ipv4() -> str:
    env_ip = os.environ.get("MGO_D2_MAC_LAN_IP", "").strip()
    if env_ip:
        return env_ip
    try:
        out = subprocess.check_output(["ipconfig", "getifaddr", "en0"], text=True, timeout=3).strip()
        if out:
            return out
    except Exception:
        pass
    s = socket.socket(socket.AF_INET, socket.SOCK_DGRAM)
    try:
        s.connect(("192.0.2.1", 80))
        return s.getsockname()[0]
    finally:
        s.close()


def format_host_port(host: str, port: int) -> str:
    return f"[{host}]:{port}" if ":" in host else f"{host}:{port}"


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
        print("ERROR: verify-ios-d2-to-mac.py requires macOS", file=sys.stderr)
        return 1

    lan_ip = detect_lan_ipv4()
    is_ipv6 = ":" in lan_ip
    admin_url = f"http://127.0.0.1:{DAEMON_PORT}"
    peer_url = f"http://{format_host_port(lan_ip, PEER_PORT)}"
    coord_url = f"http://{format_host_port(lan_ip, COORD_PORT)}"
    peer_bind_arg = format_host_port(lan_ip, PEER_PORT) if is_ipv6 else f"0.0.0.0:{PEER_PORT}"

    daemon_proc = None
    scratch_proc = None
    coord_server = None
    mac_local_sid = {"id": None}
    phase_log = []

    with tempfile.TemporaryDirectory(prefix="mgo-d2-verify-") as tmpdir:
        scratch_bin = os.path.join(tmpdir, "mgo-scratch-window")
        audit_jsonl = os.path.join(tmpdir, "mac-d2-audit.jsonl")
        comp = subprocess.run(
            ["swiftc", "-O", SCRATCH_SWIFT, "-o", scratch_bin],
            capture_output=True,
            text=True,
            timeout=30,
        )
        if comp.returncode != 0:
            raise RuntimeError(f"swiftc failed:\n{comp.stderr}")

        try:
            # 1. Start ephemeral non-mock Mac daemon with dedicated --peer-bind on LAN
            daemon_proc = subprocess.Popen(
                [
                    MGO_BIN,
                    "daemon",
                    "--bind",
                    f"127.0.0.1:{DAEMON_PORT}",
                    "--peer-bind",
                    peer_bind_arg,
                    "--node-name",
                    MAC_NODE_NAME,
                    "--audit-path",
                    audit_jsonl,
                ],
                stdout=subprocess.DEVNULL,
                stderr=subprocess.DEVNULL,
            )
            for _ in range(50):
                try:
                    code, health = http_json("GET", f"{admin_url}/api/v2/health")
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
            ready = None
            scratch_events = []
            for _ in range(20):
                raw_line = scratch_proc.stdout.readline()
                if not raw_line:
                    break
                evt = json.loads(raw_line)
                scratch_events.append(evt)
                if evt.get("event") == "ready":
                    ready = evt
                    break
            if ready is None:
                raise RuntimeError(f"scratch window never emitted ready (saw: {scratch_events})")
            cx, cy = ready["center"]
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

            # 3. Initiate 6-digit X25519 mutual-consent pairing challenge on Mac
            code, ch = http_json(
                "POST",
                f"{admin_url}/api/v2/peer/pair/init",
                {
                    "peer_id": IPHONE_NODE_ID,
                    "peer_name": "iPhone 12 Pro",
                    "base_url": "http://127.0.0.1:0",
                    "platform": "ios",
                },
            )
            if code not in (200, 201):
                raise RuntimeError(f"pair/init failed ({code}): {ch}")

            # 4. Start tiny Mac-side phase coordinator for authorize / takeover / revoke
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
                    peer_id = body.get("peer_id", IPHONE_NODE_ID)

                    if phase == "authorize":
                        sc, res = http_json(
                            "POST",
                            f"{admin_url}/api/v2/peer/authorize",
                            {"peer_id": peer_id, "scopes": ["observe", "control"]},
                        )
                    elif phase == "mac_human_takeover":
                        sc_open, sess = http_json(
                            "POST",
                            f"{admin_url}/api/v2/sessions",
                            {"device_id": "desktop:macos-local"},
                        )
                        if sc_open not in (200, 201):
                            sc, res = sc_open, sess
                        else:
                            mac_local_sid["id"] = sess["session_id"]
                            sc, res = http_json(
                                "POST",
                                f"{admin_url}/api/v2/sessions/{sess['session_id']}/human/takeover",
                                {"reason": "d2_mac_owner_preempt"},
                            )
                    elif phase == "mac_release_and_revoke":
                        rel_res = None
                        if mac_local_sid["id"]:
                            _, rel_res = http_json(
                                "POST",
                                f"{admin_url}/api/v2/sessions/{mac_local_sid['id']}/human/release",
                            )
                        sc, rev_res = http_json(
                            "POST",
                            f"{admin_url}/api/v2/peer/revoke",
                            {"peer_id": peer_id},
                        )
                        res = {"release": rel_res, "revoke": rev_res}
                    else:
                        sc, res = 400, {"error": f"unknown phase {phase}"}

                    phase_log.append({"phase": phase, "http": sc, "ts_ms": int(time.time() * 1000)})
                    out = json.dumps(res).encode("utf-8")
                    self.send_response(sc)
                    self.send_header("Content-Type", "application/json")
                    self.send_header("Content-Length", str(len(out)))
                    self.send_header("Connection", "close")
                    self.end_headers()
                    self.wfile.write(out)

            if is_ipv6:
                class ThreadingHTTPServerV6(http.server.ThreadingHTTPServer):
                    address_family = socket.AF_INET6

                coord_server = ThreadingHTTPServerV6((lan_ip, COORD_PORT), CoordHandler)
            else:
                coord_server = http.server.ThreadingHTTPServer(("0.0.0.0", COORD_PORT), CoordHandler)
            threading.Thread(target=coord_server.serve_forever, daemon=True).start()

            # 5. Launch real MgoApp on the physical iPhone 12 Pro
            env_json = json.dumps(
                {
                    "MGO_IOS_VERIFY_MODE": "d2",
                    "MGO_D2_MAC_PEER_URL": peer_url,
                    "MGO_D2_COORD_URL": coord_url,
                    "MGO_D2_MAC_NODE_ID": mac_node_id,
                    "MGO_D2_MAC_NODE_NAME": MAC_NODE_NAME,
                    "MGO_D2_IPHONE_NODE_ID": IPHONE_NODE_ID,
                    "MGO_D2_PAIRING_ID": ch["pairing_id"],
                    "MGO_D2_PAIRING_CODE": ch["pairing_code"],
                    "MGO_D2_MAC_X25519_PUB": ch["ephemeral_x25519_pubkey_hex"],
                    "MGO_D2_SCRATCH_CX": str(cx),
                    "MGO_D2_SCRATCH_CY": str(cy),
                }
            )
            cmd = [
                "xcrun",
                "devicectl",
                "device",
                "process",
                "launch",
                "--device",
                CORE_DEVICE_ID,
                "--terminate-existing",
                "--console",
                "-e",
                env_json,
                IOS_BUNDLE_ID,
            ]
            proc = subprocess.run(cmd, capture_output=True, text=True, timeout=90)
            stdout = proc.stdout or ""
            stderr = proc.stderr or ""

            iphone_result = None
            if "MGO_VERIFY_JSON_BEGIN" in stdout and "MGO_VERIFY_JSON_END" in stdout:
                body = stdout.split("MGO_VERIFY_JSON_BEGIN", 1)[1].split("MGO_VERIFY_JSON_END", 1)[0].strip()
                iphone_result = json.loads(body)

            # Give scratch window reader thread a brief settle window
            time.sleep(0.2)
            with events_lock:
                evs = list(scratch_events)
            mouse_downs = [e for e in evs if e.get("event") == "mouse_down"]
            key_downs = [e for e in evs if e.get("event") == "key_down"]
            final_text = key_downs[-1]["accumulated_text"] if key_downs else ""

            # Inspect Mac-side JSONL audit
            _, mac_audit = http_json("GET", f"{admin_url}/api/v2/audit?limit=200")
            mac_jsonl_lines = 0
            mac_jsonl_redacted = True
            if os.path.exists(audit_jsonl):
                with open(audit_jsonl, "r", encoding="utf-8") as f:
                    raw_jsonl = f.read()
                mac_jsonl_lines = len([l for l in raw_jsonl.splitlines() if l.strip()])
                mac_jsonl_redacted = ("mgo-d2-ios" not in raw_jsonl) and ("iVBORw0KGgo" not in raw_jsonl)

            scratch_verified = (
                len(mouse_downs) >= 1
                and any("mgo-d2-ios" in e.get("accumulated_text", "") for e in key_downs)
            )
            overall_passed = bool(
                proc.returncode == 0
                and iphone_result
                and iphone_result.get("passed") is True
                and scratch_verified
                and mac_audit.get("coverage_complete") is True
                and mac_jsonl_redacted
            )

            summary = {
                "passed": overall_passed,
                "is_mock": False,
                "mac_lan_ip": lan_ip,
                "mac_admin_url": admin_url,
                "mac_peer_url": peer_url,
                "devicectl_exit_code": proc.returncode,
                "phases_executed": phase_log,
                "iphone_result": iphone_result,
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
                    "all_is_mock_false": all(not e.get("is_mock", True) for e in mac_audit.get("entries", [])),
                },
            }
            if iphone_result is None:
                summary["raw_stdout"] = stdout[-2000:]
                summary["raw_stderr"] = stderr[-2000:]
            print(json.dumps(summary, indent=2))
            return 0 if overall_passed else 1
        finally:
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
            if daemon_proc is not None:
                try:
                    daemon_proc.terminate()
                    daemon_proc.wait(timeout=5)
                except Exception:
                    daemon_proc.kill()


if __name__ == "__main__":
    raise SystemExit(main())
