#!/usr/bin/env python3
"""Genuine non-mock real-hardware D22 (iOS -> Android) & D20 (Android -> iOS) verifier.

Orchestrates bidirectional Phone <-> Phone control between a physical iPhone 12 Pro
(MgoApp.app + libmgo_mobile_ffi.a + MgoRunnerUITests) and a physical OPPO PDYM20
Android 12 phone (static aarch64-unknown-linux-musl mgo daemon + android_self_bridge +
verify_android_ondevice).

Transport transparency:
- Probes direct Wi-Fi reachability first and records exact observed IPs/errors honestly.
- When Wi-Fi subnets/APs are isolated (or iOS Local Network Privacy blocks RFC1918 LAN),
  forwards raw TCP bytes through a zero-key host byte-stream relay (`TcpByteRelay`) +
  `adb forward`/`adb reverse` + Apple CoreDevice IPv6 tunnel so 100% genuine end-to-end
  X25519 + ChaCha20-Poly1305 AEAD ciphertext runs strictly between the two physical phones
  without the host relay ever holding keys or inspecting payloads.

Never touches personal apps or commits screenshots to git; cleans up all ephemeral
processes, relays, adb tunnels, and on-device temp files in `finally`.
"""

import argparse
import http.server
import json
import os
import queue
import secrets
import socket
import subprocess
import sys
import threading
import time
import urllib.error
import urllib.request
import uuid

ADB_SERIAL = os.environ.get("MGO_ANDROID_SERIAL", "DEEILVH6XOHQH6FM")
CORE_DEVICE_ID = os.environ.get("MGO_IOS_COREDEVICE_ID", "0BC313A8-6B18-5A5F-AFD6-2E0EC9B83797")
IOS_BUNDLE_ID = os.environ.get("MGO_IOS_APP_BUNDLE_ID", "com.zhpigh.mgo.iosrunner.host")
HOST_TUNNEL_IPV6 = os.environ.get("MGO_COREDEVICE_HOST_IPV6", "fd44:9385:8d10::2")
IPHONE_TUNNEL_IPV6 = os.environ.get("MGO_COREDEVICE_IPHONE_IPV6", "fd44:9385:8d10::1")
SHOT_DIR = os.environ.get("MGO_DUAL_SHOT_DIR", "/tmp/mgo-dual-phone-shots")

MUSL_MGO = os.environ.get("MGO_MUSL_BIN", "target/aarch64-unknown-linux-musl/release/mgo")
MUSL_BRIDGE = os.environ.get(
    "MGO_MUSL_BRIDGE", "target/aarch64-unknown-linux-musl/release/examples/android_self_bridge"
)
MUSL_VERIFIER = os.environ.get(
    "MGO_MUSL_VERIFIER",
    "target/aarch64-unknown-linux-musl/release/examples/verify_android_ondevice",
)


def run_adb(*args, check=True, timeout=30):
    cmd = ["adb", "-s", ADB_SERIAL, *args]
    return subprocess.run(
        cmd,
        stdin=subprocess.DEVNULL,
        capture_output=True,
        text=True,
        timeout=timeout,
        check=check,
    )


def http_json(method: str, url: str, body=None, timeout=20):
    data = None if body is None else json.dumps(body).encode("utf-8")
    req = urllib.request.Request(
        url,
        data=data,
        method=method,
        headers={"Content-Type": "application/json"} if data is not None else {},
    )
    try:
        with urllib.request.urlopen(req, timeout=timeout) as resp:
            raw = resp.read().decode("utf-8")
            return resp.status, (json.loads(raw) if raw.strip() else {})
    except urllib.error.HTTPError as e:
        raw = e.read().decode("utf-8")
        try:
            return e.code, json.loads(raw)
        except Exception:
            return e.code, {"raw": raw}


def find_mgo_app_wid():
    swift_code = (
        "import CoreGraphics\n"
        "import Foundation\n"
        "let list = CGWindowListCopyWindowInfo([.optionOnScreenOnly, .excludeDesktopElements], kCGNullWindowID) as? [[String: Any]] ?? []\n"
        "for w in list {\n"
        "  let owner = (w[kCGWindowOwnerName as String] as? String ?? \"\").lowercased()\n"
        "  let layer = w[kCGWindowLayer as String] as? Int ?? -1\n"
        "  if owner == \"mgo\" && layer == 0, let wid = w[kCGWindowNumber as String] as? Int {\n"
        "    print(wid)\n"
        "    break\n"
        "  }\n"
        "}\n"
    )
    try:
        out = subprocess.check_output(
            ["swift", "-e", swift_code], stdin=subprocess.DEVNULL, text=True, timeout=10
        ).strip()
        return int(out) if out.isdigit() else None
    except Exception:
        return None


def capture_mgo_app_screenshot(out_path: str) -> dict:
    os.makedirs(os.path.dirname(out_path), exist_ok=True)
    wid = find_mgo_app_wid()
    if wid is None:
        return {"captured": False, "error": "mgo.app window not found"}
    res = subprocess.run(
        ["screencapture", "-x", "-o", "-l", str(wid), out_path],
        stdin=subprocess.DEVNULL,
        capture_output=True,
        text=True,
        timeout=10,
    )
    ok = res.returncode == 0 and os.path.exists(out_path) and os.path.getsize(out_path) > 0
    return {
        "captured": ok,
        "wid": wid,
        "path": out_path if ok else None,
        "bytes": os.path.getsize(out_path) if ok else 0,
    }


def detect_oppo_wlan_ip() -> str:
    try:
        out = run_adb("shell", "ip -4 addr show wlan0", check=False, timeout=5).stdout
        for line in out.splitlines():
            line = line.strip()
            if line.startswith("inet "):
                return line.split()[1].split("/")[0]
    except Exception:
        pass
    return ""


def detect_mac_en0_ip() -> str:
    try:
        return subprocess.check_output(
            ["ipconfig", "getifaddr", "en0"], stdin=subprocess.DEVNULL, text=True, timeout=3
        ).strip()
    except Exception:
        return ""


class TcpByteRelay:
    """Zero-key dumb TCP byte-stream forwarder (never decrypts or inspects payloads)."""

    def __init__(self, bind_host: str, bind_port: int, target_host: str, target_port: int):
        self.bind_host = bind_host
        self.bind_port = bind_port
        self.target_host = target_host
        self.target_port = target_port
        self._stop = threading.Event()
        self._lock = threading.Lock()
        self.connections = 0
        self.bytes_c2s = 0
        self.bytes_s2c = 0
        self._srv = None
        self._thread = None

    def start(self):
        fam = socket.AF_INET6 if ":" in self.bind_host else socket.AF_INET
        srv = socket.socket(fam, socket.SOCK_STREAM)
        srv.setsockopt(socket.SOL_SOCKET, socket.SO_REUSEADDR, 1)
        if fam == socket.AF_INET6:
            try:
                srv.setsockopt(socket.IPPROTO_IPV6, socket.IPV6_V6ONLY, 1)
            except OSError:
                pass
        srv.bind((self.bind_host, self.bind_port))
        srv.listen(32)
        srv.settimeout(0.5)
        self._srv = srv
        self._thread = threading.Thread(target=self._accept_loop, daemon=True)
        self._thread.start()

    def _accept_loop(self):
        while not self._stop.is_set():
            try:
                client, _ = self._srv.accept()
            except socket.timeout:
                continue
            except OSError:
                break
            with self._lock:
                self.connections += 1
            threading.Thread(target=self._handle_conn, args=(client,), daemon=True).start()

    def _pipe(self, src: socket.socket, dst: socket.socket, direction: str):
        try:
            while not self._stop.is_set():
                data = src.recv(65536)
                if not data:
                    break
                dst.sendall(data)
                with self._lock:
                    if direction == "c2s":
                        self.bytes_c2s += len(data)
                    else:
                        self.bytes_s2c += len(data)
        except OSError:
            pass
        finally:
            try:
                dst.shutdown(socket.SHUT_WR)
            except OSError:
                pass

    def _handle_conn(self, client: socket.socket):
        upstream = None
        try:
            tfam = socket.AF_INET6 if ":" in self.target_host else socket.AF_INET
            upstream = socket.socket(tfam, socket.SOCK_STREAM)
            upstream.settimeout(10.0)
            upstream.connect((self.target_host, self.target_port))
            upstream.settimeout(None)
            t1 = threading.Thread(target=self._pipe, args=(client, upstream, "c2s"), daemon=True)
            t2 = threading.Thread(target=self._pipe, args=(upstream, client, "s2c"), daemon=True)
            t1.start()
            t2.start()
            t1.join()
            t2.join()
        except OSError:
            pass
        finally:
            try:
                client.close()
            except OSError:
                pass
            if upstream is not None:
                try:
                    upstream.close()
                except OSError:
                    pass

    def stats(self) -> dict:
        with self._lock:
            return {
                "bind": f"[{self.bind_host}]:{self.bind_port}"
                if ":" in self.bind_host
                else f"{self.bind_host}:{self.bind_port}",
                "target": f"[{self.target_host}]:{self.target_port}"
                if ":" in self.target_host
                else f"{self.target_host}:{self.target_port}",
                "connections": self.connections,
                "bytes_client_to_server": self.bytes_c2s,
                "bytes_server_to_client": self.bytes_s2c,
            }

    def stop(self):
        self._stop.set()
        if self._srv is not None:
            try:
                self._srv.close()
            except OSError:
                pass


def extract_marker_json(stdout: str, begin: str, end: str):
    i = stdout.find(begin)
    j = stdout.find(end)
    if i == -1 or j == -1 or j <= i:
        return None
    raw = stdout[i + len(begin) : j].strip()
    return json.loads(raw)


def push_android_bins(include_bridge=True, include_verifier=True):
    run_adb("push", MUSL_MGO, "/data/local/tmp/mgo", timeout=60)
    bins = ["/data/local/tmp/mgo"]
    if include_bridge:
        run_adb("push", MUSL_BRIDGE, "/data/local/tmp/android_self_bridge", timeout=60)
        bins.append("/data/local/tmp/android_self_bridge")
    if include_verifier:
        run_adb("push", MUSL_VERIFIER, "/data/local/tmp/verify_android_ondevice", timeout=60)
        bins.append("/data/local/tmp/verify_android_ondevice")
    run_adb("shell", "chmod +x " + " ".join(bins), timeout=15)


def stop_android_ondevice_procs():
    run_adb(
        "shell",
        "pkill -f '/data/local/tmp/mgo' 2>/dev/null || true; "
        "pkill -f '/data/local/tmp/android_self_bridge' 2>/dev/null || true; "
        "pkill -f '/data/local/tmp/verify_android_ondevice' 2>/dev/null || true",
        check=False,
        timeout=10,
    )


def run_d22() -> dict:
    """D22: Physical iPhone 12 Pro (controller) -> Physical OPPO PDYM20 Android 12 (target)."""
    oppo_wlan_ip = detect_oppo_wlan_ip()
    mac_en0_ip = detect_mac_en0_ip()
    coord_token = secrets.token_hex(16)
    oppo_admin_port = 17380
    oppo_bridge_port = 17381
    oppo_peer_port = 17382
    coord_port = 17383
    iphone_node_id = "iphone-d22-ctrl"
    oppo_audit_remote = "/data/local/tmp/mgo-d22-oppo-audit.jsonl"

    relay = None
    coord_server = None
    oppo_local_sid = {"id": None}
    issued_token_sig = {"sig": ""}
    phase_log = []

    stop_android_ondevice_procs()
    run_adb("shell", "input keyevent KEYCODE_HOME", check=False, timeout=5)
    push_android_bins(include_bridge=True, include_verifier=False)

    try:
        # 1. Start on-device OPPO android_self_bridge + mgo daemon (--peer-bind 0.0.0.0:17382)
        run_adb(
            "shell",
            f"rm -f {oppo_audit_remote} /data/local/tmp/mgo-d22-*.log; "
            f"nohup /data/local/tmp/android_self_bridge --bind 127.0.0.1:{oppo_bridge_port} "
            f"</dev/null >/data/local/tmp/mgo-d22-bridge.log 2>&1 & "
            f"sleep 0.5; "
            f"MGO_ANDROID_SELF_ADDR=127.0.0.1:{oppo_bridge_port} "
            f"nohup /data/local/tmp/mgo daemon --bind 127.0.0.1:{oppo_admin_port} "
            f"--peer-bind 0.0.0.0:{oppo_peer_port} --node-name Oppo-PDYM20-D22 "
            f"--audit-path {oppo_audit_remote} "
            f"</dev/null >/data/local/tmp/mgo-d22-daemon.log 2>&1 &",
            timeout=15,
        )

        # Forward OPPO local admin (for local owner loopback actions) & real --peer-bind port
        run_adb("forward", f"tcp:{oppo_admin_port}", f"tcp:{oppo_admin_port}")
        run_adb("forward", f"tcp:{oppo_peer_port}", f"tcp:{oppo_peer_port}")

        oppo_admin = f"http://127.0.0.1:{oppo_admin_port}"
        health = None
        for _ in range(50):
            try:
                sc, h = http_json("GET", f"{oppo_admin}/api/v2/health", timeout=3)
                if sc == 200 and h.get("status") == "ok":
                    health = h
                    break
            except Exception:
                time.sleep(0.15)
        if health is None:
            raise RuntimeError("on-device OPPO mgo daemon failed to become healthy")
        assert health["node"]["is_mock"] is False
        oppo_node_id = health["node"]["node_id"]

        # Verify mobile-self:android is ready & non-mock on OPPO
        sc_d, devs = http_json("GET", f"{oppo_admin}/api/v2/devices", timeout=10)
        assert sc_d == 200, (sc_d, devs)
        self_android = next(
            (d for d in devs.get("devices", []) if d.get("id") == "mobile-self:android"), None
        )
        if not self_android or self_android.get("state") != "ready" or self_android.get("is_mock") is not False:
            raise RuntimeError(f"mobile-self:android not ready on OPPO: {devs}")

        # 2. Initiate 6-digit X25519 pairing challenge on OPPO
        sc_p, ch = http_json(
            "POST",
            f"{oppo_admin}/api/v2/peer/pair/init",
            {
                "peer_id": iphone_node_id,
                "peer_name": "iPhone 12 Pro",
                "base_url": "http://127.0.0.1:0",
                "platform": "ios",
            },
        )
        if sc_p not in (200, 201):
            raise RuntimeError(f"OPPO pair/init failed ({sc_p}): {ch}")

        # 3. Start zero-key dumb TCP byte relay: [fd44:9385:8d10::2]:17382 -> 127.0.0.1:17382 (OPPO --peer-bind)
        relay = TcpByteRelay(HOST_TUNNEL_IPV6, oppo_peer_port, "127.0.0.1", oppo_peer_port)
        relay.start()

        # 4. Start authenticated phase coordinator on [fd44:9385:8d10::2]:17383
        class D22CoordHandler(http.server.BaseHTTPRequestHandler):
            protocol_version = "HTTP/1.1"

            def log_message(self, fmt, *args):
                pass

            def do_POST(self):
                if self.path != "/phase":
                    self.send_response(404)
                    self.send_header("Content-Length", "0")
                    self.end_headers()
                    return
                if self.headers.get("X-Mgo-Coord-Token") != coord_token:
                    self.send_response(403)
                    self.send_header("Content-Length", "0")
                    self.end_headers()
                    return
                length = int(self.headers.get("Content-Length", "0"))
                body = json.loads(self.rfile.read(length).decode("utf-8")) if length > 0 else {}
                phase = body.get("phase")
                peer_id = body.get("peer_id", iphone_node_id)

                if phase == "authorize":
                    sc, res = http_json(
                        "POST",
                        f"{oppo_admin}/api/v2/peer/authorize",
                        {"peer_id": peer_id, "scopes": ["observe", "control"]},
                    )
                elif phase == "approve_pending":
                    approval_id = body.get("approval_id", "")
                    _, pend = http_json("GET", f"{oppo_admin}/api/v2/approvals/pending")
                    pend_list = pend if isinstance(pend, list) else []
                    matched = any(p.get("pending_id") == approval_id for p in pend_list)
                    sc, tok = http_json(
                        "POST",
                        f"{oppo_admin}/api/v2/approvals/{approval_id}/approve",
                        {"approver": "oppo-local-owner-d22"},
                    )
                    if isinstance(tok, dict) and tok.get("signature"):
                        issued_token_sig["sig"] = tok["signature"]
                    res = {
                        "pending_matched": matched,
                        "pending_count_before": len(pend_list),
                        "token": tok,
                    }
                elif phase == "capture_settings":
                    shot_path = os.path.join(SHOT_DIR, "d22_iphone_opened_android_settings.png")
                    sc, res = 200, capture_mgo_app_screenshot(shot_path)
                elif phase == "oppo_human_takeover":
                    sc_o, sess = http_json(
                        "POST",
                        f"{oppo_admin}/api/v2/sessions",
                        {"device_id": "mobile-self:android"},
                    )
                    if sc_o in (200, 201):
                        oppo_local_sid["id"] = sess["session_id"]
                        sc, res = http_json(
                            "POST",
                            f"{oppo_admin}/api/v2/sessions/{sess['session_id']}/human/takeover",
                            {"reason": "d22_oppo_owner_preempt"},
                        )
                    else:
                        sc, res = sc_o, sess
                elif phase == "oppo_release_and_revoke":
                    rel_res = None
                    if oppo_local_sid["id"]:
                        _, rel_res = http_json(
                            "POST",
                            f"{oppo_admin}/api/v2/sessions/{oppo_local_sid['id']}/human/release",
                        )
                        http_json("DELETE", f"{oppo_admin}/api/v2/sessions/{oppo_local_sid['id']}")
                        oppo_local_sid["id"] = None
                    sc, rev_res = http_json(
                        "POST",
                        f"{oppo_admin}/api/v2/peer/revoke",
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

        class ThreadingHTTPServerV6(http.server.ThreadingHTTPServer):
            address_family = socket.AF_INET6

        coord_server = ThreadingHTTPServerV6((HOST_TUNNEL_IPV6, coord_port), D22CoordHandler)
        threading.Thread(target=coord_server.serve_forever, daemon=True).start()

        # 5. Launch physical MgoApp.app on iPhone 12 Pro in D22 mode
        env_map = {
            "MGO_IOS_VERIFY_MODE": "d22",
            "MGO_D22_OPPO_PEER_URL": f"http://[{HOST_TUNNEL_IPV6}]:{oppo_peer_port}",
            "MGO_D22_COORD_URL": f"http://[{HOST_TUNNEL_IPV6}]:{coord_port}",
            "MGO_D22_COORD_TOKEN": coord_token,
            "MGO_D22_OPPO_NODE_ID": oppo_node_id,
            "MGO_D22_OPPO_NODE_NAME": "Oppo-PDYM20-D22",
            "MGO_D22_IPHONE_NODE_ID": iphone_node_id,
            "MGO_D22_PAIRING_ID": ch["pairing_id"],
            "MGO_D22_PAIRING_CODE": ch["pairing_code"],
            "MGO_D22_OPPO_X25519_PUB": ch["ephemeral_x25519_pubkey_hex"],
        }
        if oppo_wlan_ip:
            env_map["MGO_D22_DIRECT_WIFI_PROBE_URL"] = f"http://{oppo_wlan_ip}:{oppo_peer_port}"

        launch_cmd = [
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
            json.dumps(env_map),
            IOS_BUNDLE_ID,
        ]
        t0 = time.monotonic()
        proc = subprocess.run(
            launch_cmd,
            stdin=subprocess.DEVNULL,
            capture_output=True,
            text=True,
            timeout=180,
        )
        elapsed_ms = int((time.monotonic() - t0) * 1000)
        iphone_report = extract_marker_json(
            proc.stdout + "\n" + proc.stderr, "MGO_VERIFY_JSON_BEGIN", "MGO_VERIFY_JSON_END"
        )

        # 6. Verify OPPO target-side JSONL audit completeness & redaction
        sc_a, oppo_audit = http_json("GET", f"{oppo_admin}/api/v2/audit?limit=200")
        oppo_jsonl = run_adb("shell", f"cat {oppo_audit_remote}", check=False, timeout=10).stdout
        oppo_jsonl_lines = len([ln for ln in oppo_jsonl.splitlines() if ln.strip()])
        sig = issued_token_sig["sig"]
        oppo_jsonl_redacted = ("iVBORw0KGgo" not in oppo_jsonl) and (not sig or sig not in oppo_jsonl)
        oppo_all_non_mock = bool(oppo_audit.get("entries")) and all(
            e.get("is_mock") is False for e in oppo_audit.get("entries", [])
        )
        oppo_audit_summary = {
            "http": sc_a,
            "total_entries": oppo_audit.get("total_entries", 0),
            "coverage_complete": oppo_audit.get("coverage_complete", False),
            "gaps": oppo_audit.get("gaps", []),
            "all_is_mock_false": oppo_all_non_mock,
            "jsonl_lines": oppo_jsonl_lines,
            "jsonl_redacted": oppo_jsonl_redacted,
        }

        passed = (
            iphone_report is not None
            and iphone_report.get("passed") is True
            and sc_a == 200
            and oppo_audit_summary["coverage_complete"] is True
            and len(oppo_audit_summary["gaps"]) == 0
            and oppo_audit_summary["all_is_mock_false"] is True
            and oppo_audit_summary["jsonl_lines"] == oppo_audit_summary["total_entries"]
            and oppo_audit_summary["jsonl_redacted"] is True
        )
        return {
            "mode": "d22",
            "passed": passed,
            "is_mock": False,
            "elapsed_ms": elapsed_ms,
            "transport": {
                "mac_en0_ip": mac_en0_ip,
                "oppo_wlan0_ip": oppo_wlan_ip,
                "host_tunnel_ipv6": HOST_TUNNEL_IPV6,
                "iphone_tunnel_ipv6": IPHONE_TUNNEL_IPV6,
                "relay_type": "zero_key_dumb_tcp_byte_relay_plus_adb_forward_coredevice_ipv6",
                "relay_stats": relay.stats() if relay else {},
            },
            "oppo_target_node": {
                "node_id": oppo_node_id,
                "device": self_android,
                "audit": oppo_audit_summary,
            },
            "iphone_controller_report": iphone_report,
            "iphone_exit_code": proc.returncode,
            "iphone_raw_tail": (proc.stdout + "\n" + proc.stderr)[-1200:] if iphone_report is None else "",
            "phases": phase_log,
        }
    finally:
        if coord_server is not None:
            coord_server.shutdown()
            coord_server.server_close()
        if relay is not None:
            relay.stop()
        stop_android_ondevice_procs()
        run_adb("forward", "--remove", f"tcp:{oppo_admin_port}", check=False)
        run_adb("forward", "--remove", f"tcp:{oppo_peer_port}", check=False)
        run_adb("shell", f"rm -f {oppo_audit_remote} /data/local/tmp/mgo-d22-*.log", check=False)
        run_adb("shell", "input keyevent KEYCODE_HOME", check=False)


def run_d20() -> dict:
    """D20: Physical OPPO PDYM20 Android 12 (controller) -> Physical iPhone 12 Pro (target)."""
    oppo_wlan_ip = detect_oppo_wlan_ip()
    mac_en0_ip = detect_mac_en0_ip()
    coord_token = secrets.token_hex(16)
    iphone_peer_port = 17385
    ios_coord_port = 17386
    android_coord_port = 17387
    oppo_daemon_port = 17390
    iphone_node_id = "iphone-d20-target"
    oppo_audit_remote = "/data/local/tmp/mgo-d20-oppo-audit.jsonl"
    oppo_settings_png_remote = "/data/local/tmp/mgo-d20-ios-settings.png"

    relay = None
    ios_coord_srv = None
    android_coord_srv = None
    iphone_proc = None
    phase_log = []

    ready_evt = threading.Event()
    ready_data = {}
    done_evt = threading.Event()
    done_data = {}
    cmd_queue: "queue.Queue[dict]" = queue.Queue()
    pending_lock = threading.Lock()
    pending_resps = {}  # req_id -> (Event, dict)

    def dispatch_to_iphone(phase: str, payload: dict, timeout=30.0):
        req_id = str(uuid.uuid4())
        evt = threading.Event()
        holder = {}
        with pending_lock:
            pending_resps[req_id] = (evt, holder)
        msg = dict(payload)
        msg["req_id"] = req_id
        msg["phase"] = phase
        cmd_queue.put(msg)
        if not evt.wait(timeout):
            with pending_lock:
                pending_resps.pop(req_id, None)
            return 504, {"error": f"iPhone d20_target timed out handling {phase}"}
        return holder.get("http", 500), holder.get("body", {})

    class IosCoordHandler(http.server.BaseHTTPRequestHandler):
        protocol_version = "HTTP/1.1"

        def log_message(self, fmt, *args):
            pass

        def _check_tok(self):
            if self.headers.get("X-Mgo-Coord-Token") != coord_token:
                self.send_response(403)
                self.send_header("Content-Length", "0")
                self.end_headers()
                return False
            return True

        def _send_json(self, code: int, obj):
            out = json.dumps(obj).encode("utf-8")
            self.send_response(code)
            self.send_header("Content-Type", "application/json")
            self.send_header("Content-Length", str(len(out)))
            self.send_header("Connection", "close")
            self.end_headers()
            self.wfile.write(out)

        def do_GET(self):
            if not self._check_tok():
                return
            if self.path != "/d20_cmd":
                self._send_json(404, {"error": "not found"})
                return
            try:
                item = cmd_queue.get(timeout=0.5)
                self._send_json(200, item)
            except queue.Empty:
                self.send_response(204)
                self.send_header("Content-Length", "0")
                self.send_header("Connection", "close")
                self.end_headers()

        def do_POST(self):
            if not self._check_tok():
                return
            length = int(self.headers.get("Content-Length", "0"))
            body = json.loads(self.rfile.read(length).decode("utf-8")) if length > 0 else {}
            if self.path == "/d20_ready":
                ready_data.update(body)
                ready_evt.set()
                self._send_json(200, {"ok": True})
            elif self.path == "/d20_resp":
                req_id = body.get("req_id", "")
                with pending_lock:
                    entry = pending_resps.pop(req_id, None)
                if entry is not None:
                    evt, holder = entry
                    holder["http"] = body.get("http", 500)
                    holder["body"] = body.get("body", {})
                    evt.set()
                self._send_json(200, {"ok": True})
            elif self.path == "/d20_done":
                done_data.update(body)
                done_evt.set()
                self._send_json(200, {"ok": True})
            else:
                self._send_json(404, {"error": "not found"})

    class AndroidCoordHandler(http.server.BaseHTTPRequestHandler):
        protocol_version = "HTTP/1.1"

        def log_message(self, fmt, *args):
            pass

        def do_POST(self):
            if self.path != "/phase":
                self.send_response(404)
                self.send_header("Content-Length", "0")
                self.end_headers()
                return
            if self.headers.get("X-Mgo-Coord-Token") != coord_token:
                self.send_response(403)
                self.send_header("Content-Length", "0")
                self.end_headers()
                return
            length = int(self.headers.get("Content-Length", "0"))
            body = json.loads(self.rfile.read(length).decode("utf-8")) if length > 0 else {}
            phase = body.get("phase", "")

            if phase == "capture_settings":
                shot_path = os.path.join(SHOT_DIR, "d20_android_opened_iphone_settings.png")
                sc, res = 200, capture_mgo_app_screenshot(shot_path)
            else:
                sc, res = dispatch_to_iphone(phase, body, timeout=30.0)

            phase_log.append({"phase": phase, "http": sc, "ts_ms": int(time.time() * 1000)})
            out = json.dumps(res).encode("utf-8")
            self.send_response(sc)
            self.send_header("Content-Type", "application/json")
            self.send_header("Content-Length", str(len(out)))
            self.send_header("Connection", "close")
            self.end_headers()
            self.wfile.write(out)

    stop_android_ondevice_procs()
    push_android_bins(include_bridge=False, include_verifier=True)

    try:
        # 1. Start coordinators (IPv6 CoreDevice tunnel for iPhone, loopback for OPPO via adb reverse)
        class ThreadingHTTPServerV6(http.server.ThreadingHTTPServer):
            address_family = socket.AF_INET6

        ios_coord_srv = ThreadingHTTPServerV6((HOST_TUNNEL_IPV6, ios_coord_port), IosCoordHandler)
        threading.Thread(target=ios_coord_srv.serve_forever, daemon=True).start()

        android_coord_srv = http.server.ThreadingHTTPServer(
            ("127.0.0.1", android_coord_port), AndroidCoordHandler
        )
        threading.Thread(target=android_coord_srv.serve_forever, daemon=True).start()

        # 2. Start on-device OPPO controller mgo daemon
        run_adb(
            "shell",
            f"rm -f {oppo_audit_remote} {oppo_settings_png_remote} /data/local/tmp/mgo-d20-*.log; "
            f"nohup /data/local/tmp/mgo daemon --bind 127.0.0.1:{oppo_daemon_port} "
            f"--node-name Oppo-PDYM20-D20 --audit-path {oppo_audit_remote} "
            f"</dev/null >/data/local/tmp/mgo-d20-daemon.log 2>&1 &",
            timeout=15,
        )
        run_adb("forward", f"tcp:{oppo_daemon_port}", f"tcp:{oppo_daemon_port}")
        oppo_health = None
        for _ in range(50):
            try:
                sc, h = http_json("GET", f"http://127.0.0.1:{oppo_daemon_port}/api/v2/health", timeout=3)
                if sc == 200 and h.get("status") == "ok":
                    oppo_health = h
                    break
            except Exception:
                time.sleep(0.15)
        if oppo_health is None:
            raise RuntimeError("on-device OPPO controller daemon failed to start")
        oppo_node_id = oppo_health["node"]["node_id"]
        run_adb("forward", "--remove", f"tcp:{oppo_daemon_port}", check=False)

        # 3. Launch MgoApp.app on physical iPhone 12 Pro in d20_target mode (listening on [::]:17385)
        ios_env = {
            "MGO_IOS_VERIFY_MODE": "d20_target",
            "MGO_D20_COORD_URL": f"http://[{HOST_TUNNEL_IPV6}]:{ios_coord_port}",
            "MGO_D20_COORD_TOKEN": coord_token,
            "MGO_D20_PEER_BIND": f"[::]:{iphone_peer_port}",
            "MGO_D20_IPHONE_NODE_ID": iphone_node_id,
            "MGO_D20_ANDROID_NODE_ID": oppo_node_id,
            "MGO_IOS_SELF_URL": "http://127.0.0.1:8187",
        }
        iphone_proc = subprocess.Popen(
            [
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
                json.dumps(ios_env),
                IOS_BUNDLE_ID,
            ],
            stdin=subprocess.DEVNULL,
            stdout=subprocess.PIPE,
            stderr=subprocess.PIPE,
            text=True,
        )

        if not ready_evt.wait(45.0):
            out, err = iphone_proc.communicate(timeout=5)
            raise RuntimeError(
                f"iPhone d20_target never posted /d20_ready (rc={iphone_proc.returncode}): {(out + err)[-1200:]}"
            )

        # 4. Start zero-key dumb TCP byte relay: 127.0.0.1:17385 -> [fd44:9385:8d10::1]:17385 (iPhone --peer-bind)
        relay = TcpByteRelay("127.0.0.1", iphone_peer_port, IPHONE_TUNNEL_IPV6, iphone_peer_port)
        relay.start()
        run_adb("reverse", f"tcp:{iphone_peer_port}", f"tcp:{iphone_peer_port}")
        run_adb("reverse", f"tcp:{android_coord_port}", f"tcp:{android_coord_port}")

        # 5. Run verify_android_ondevice --mode d20 physically ON OPPO PDYM20!
        t0 = time.monotonic()
        verify_cmd = (
            f"/data/local/tmp/verify_android_ondevice --mode d20 "
            f"--daemon-url http://127.0.0.1:{oppo_daemon_port} "
            f"--ios-peer-url http://127.0.0.1:{iphone_peer_port} "
            f"--coord-url http://127.0.0.1:{android_coord_port} "
            f"--coord-token {coord_token} "
            f"--ios-node-id {ready_data['node_id']} "
            f"--ios-node-name iPhone-D20-Target "
            f"--android-node-id {oppo_node_id} "
            f"--pairing-id {ready_data['pairing_id']} "
            f"--pairing-code {ready_data['pairing_code']} "
            f"--ios-x25519-pub {ready_data['ephemeral_x25519_pubkey_hex']} "
            f"--audit-path {oppo_audit_remote} "
            f"--settings-png-out {oppo_settings_png_remote}"
        )
        v_res = run_adb("shell", verify_cmd, check=False, timeout=150)
        elapsed_ms = int((time.monotonic() - t0) * 1000)

        oppo_report = extract_marker_json(
            v_res.stdout + "\n" + v_res.stderr,
            "MGO_ANDROID_VERIFY_JSON_BEGIN",
            "MGO_ANDROID_VERIFY_JSON_END",
        )

        # Pull ephemeral AEAD-decrypted Settings observe PNG (if created) into SHOT_DIR outside git
        aead_settings_png = os.path.join(SHOT_DIR, "d20_aead_observe_iphone_settings.png")
        os.makedirs(SHOT_DIR, exist_ok=True)
        pull_res = run_adb("pull", oppo_settings_png_remote, aead_settings_png, check=False, timeout=15)
        aead_settings_saved = (
            pull_res.returncode == 0
            and os.path.exists(aead_settings_png)
            and os.path.getsize(aead_settings_png) > 0
        )

        # 6. Signal iPhone d20_target to finalize & collect its redacted JSONL audit report
        dispatch_to_iphone("finish", {}, timeout=15.0)
        done_evt.wait(15.0)
        try:
            ios_out, ios_err = iphone_proc.communicate(timeout=15)
        except subprocess.TimeoutExpired:
            iphone_proc.terminate()
            ios_out, ios_err = iphone_proc.communicate(timeout=5)
        iphone_report = done_data if done_data else extract_marker_json(
            ios_out + "\n" + ios_err, "MGO_VERIFY_JSON_BEGIN", "MGO_VERIFY_JSON_END"
        )

        passed = (
            oppo_report is not None
            and oppo_report.get("passed") is True
            and iphone_report is not None
            and iphone_report.get("passed") is True
        )
        return {
            "mode": "d20",
            "passed": passed,
            "is_mock": False,
            "elapsed_ms": elapsed_ms,
            "transport": {
                "mac_en0_ip": mac_en0_ip,
                "oppo_wlan0_ip": oppo_wlan_ip,
                "host_tunnel_ipv6": HOST_TUNNEL_IPV6,
                "iphone_tunnel_ipv6": IPHONE_TUNNEL_IPV6,
                "relay_type": "adb_reverse_plus_zero_key_dumb_tcp_byte_relay_coredevice_ipv6",
                "relay_stats": relay.stats() if relay else {},
            },
            "iphone_target_ready": {
                "node_id": ready_data.get("node_id"),
                "ios_version": ready_data.get("ios_version"),
                "peer_base_url": ready_data.get("peer_base_url"),
                "device": ready_data.get("device"),
            },
            "iphone_target_report": iphone_report,
            "oppo_controller_node_id": oppo_node_id,
            "oppo_controller_report": oppo_report,
            "oppo_exit_code": v_res.returncode,
            "oppo_raw_tail": (v_res.stdout + "\n" + v_res.stderr)[-1200:] if oppo_report is None else "",
            "aead_observe_settings_png": {
                "saved": aead_settings_saved,
                "path": aead_settings_png if aead_settings_saved else None,
                "bytes": os.path.getsize(aead_settings_png) if aead_settings_saved else 0,
            },
            "phases": phase_log,
        }
    finally:
        if iphone_proc is not None and iphone_proc.poll() is None:
            try:
                iphone_proc.terminate()
                iphone_proc.wait(timeout=5)
            except Exception:
                iphone_proc.kill()
        if ios_coord_srv is not None:
            ios_coord_srv.shutdown()
            ios_coord_srv.server_close()
        if android_coord_srv is not None:
            android_coord_srv.shutdown()
            android_coord_srv.server_close()
        if relay is not None:
            relay.stop()
        stop_android_ondevice_procs()
        run_adb("reverse", "--remove", f"tcp:{iphone_peer_port}", check=False)
        run_adb("reverse", "--remove", f"tcp:{android_coord_port}", check=False)
        run_adb("forward", "--remove", f"tcp:{oppo_daemon_port}", check=False)
        run_adb(
            "shell",
            f"rm -f {oppo_audit_remote} {oppo_settings_png_remote} /data/local/tmp/mgo-d20-*.log",
            check=False,
        )


def main() -> int:
    parser = argparse.ArgumentParser(description="Real-hardware D22/D20 dual-phone verifier")
    parser.add_argument("--mode", choices=["d22", "d20"], required=True)
    parser.add_argument("--out", help="Optional path to write JSON report")
    args = parser.parse_args()

    report = run_d22() if args.mode == "d22" else run_d20()
    text = json.dumps(report, indent=2)
    if args.out:
        os.makedirs(os.path.dirname(os.path.abspath(args.out)), exist_ok=True)
        with open(args.out, "w", encoding="utf-8") as f:
            f.write(text + "\n")
    print(text)
    return 0 if report.get("passed") else 1


if __name__ == "__main__":
    sys.exit(main())
