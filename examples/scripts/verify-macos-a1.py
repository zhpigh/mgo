#!/usr/bin/env python3
"""Zero-side-effect real-host A1 (macOS -> macOS) E2E verifier.

Starts a real non-mock `mgo daemon` on an ephemeral loopback port and an isolated
floating Cocoa scratch window (`macos-scratch-window.swift`), then drives ONLY the
scratch window through all three AI harness surfaces:
  1. CLI (`mgo doctor --json`, `mgo sessions`, `mgo observe`, `mgo action --json`, `mgo takeover/release`, `mgo audit`)
  2. MCP stdio JSON-RPC 2.0 (`mgo mcp` 17-tool interface)
  3. Direct REST cross-session 0ms human preemption (S1 human/input preempts S2 AI)

Never touches any user application and cleanly closes both scratch window and daemon on exit.
"""

import json
import os
import socket
import subprocess
import sys
import tempfile
import time
import urllib.error
import urllib.request
import uuid

SCRIPT_DIR = os.path.dirname(os.path.abspath(__file__))
SCRATCH_SWIFT = os.path.join(SCRIPT_DIR, "macos-scratch-window.swift")
MGO_BIN = os.environ.get("MGO_BIN", "./target/debug/mgo")
DEVICE_ID = "desktop:macos-local"


def pick_ephemeral_port() -> int:
    with socket.socket(socket.AF_INET, socket.SOCK_STREAM) as s:
        s.bind(("127.0.0.1", 0))
        return s.getsockname()[1]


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
        return e.code, json.loads(e.read().decode("utf-8"))


def run_cli(base_url: str, *args: str, check: bool = True):
    cmd = [MGO_BIN, "--daemon-url", base_url, "--json", *args]
    res = subprocess.run(cmd, capture_output=True, text=True, timeout=20)
    parsed = json.loads(res.stdout) if res.stdout.strip() else {}
    if check and res.returncode != 0:
        raise RuntimeError(f"CLI failed ({res.returncode}): {cmd}\nstdout={res.stdout}\nstderr={res.stderr}")
    return res.returncode, parsed


def main() -> int:
    if sys.platform != "darwin":
        print("ERROR: verify-macos-a1.py requires macOS", file=sys.stderr)
        return 1

    port = pick_ephemeral_port()
    base_url = f"http://127.0.0.1:{port}"
    daemon_proc = None
    scratch_proc = None
    mcp_proc = None

    with tempfile.TemporaryDirectory(prefix="mgo-a1-verify-") as tmpdir:
        scratch_bin = os.path.join(tmpdir, "mgo-scratch-window")
        comp = subprocess.run(
            ["swiftc", "-O", SCRATCH_SWIFT, "-o", scratch_bin],
            capture_output=True,
            text=True,
            timeout=30,
        )
        if comp.returncode != 0:
            raise RuntimeError(f"swiftc failed:\n{comp.stderr}")

        try:
            # 1. Start real non-mock daemon on ephemeral loopback port
            daemon_proc = subprocess.Popen(
                [MGO_BIN, "daemon", "--bind", f"127.0.0.1:{port}", "--node-name", "a1-real-host"],
                stdout=subprocess.DEVNULL,
                stderr=subprocess.DEVNULL,
            )
            for _ in range(50):
                try:
                    code, health = http_json("GET", f"{base_url}/api/v2/health")
                    if code == 200 and health.get("status") == "ok":
                        break
                except Exception:
                    time.sleep(0.1)
            else:
                raise RuntimeError("mgo daemon failed to become healthy")
            assert health["node"]["is_mock"] is False

            # 2. Spawn isolated floating Cocoa scratch window
            scratch_proc = subprocess.Popen(
                [scratch_bin, "--rect", "120,120,420,260", "--timeout", "90"],
                stdin=subprocess.PIPE,
                stdout=subprocess.PIPE,
                stderr=subprocess.DEVNULL,
                text=True,
            )
            assert scratch_proc.stdin is not None and scratch_proc.stdout is not None
            ready = json.loads(scratch_proc.stdout.readline())
            assert ready["event"] == "ready"
            cx, cy = ready["center"]
            rx, ry, rw, rh = ready["cg_rect"]
            assert rx + 16 <= cx <= rx + rw - 16 and ry + 16 <= cy <= ry + rh - 16

            # Collect scratch events asynchronously via a small reader thread
            import threading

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

            reader_t = threading.Thread(target=read_scratch, daemon=True)
            reader_t.start()

            def wait_event(pred, timeout_s=3.0):
                end = time.monotonic() + timeout_s
                while time.monotonic() < end:
                    with events_lock:
                        if pred(scratch_events):
                            return True
                    time.sleep(0.03)
                return False

            # 3. Doctor + GET /api/v2/devices discovery (is_mock=false, state=ready)
            _, doctor = run_cli(base_url, "doctor")
            assert doctor["host_platform"] == "macos"
            assert doctor["macos_accessibility_trusted"] is True
            assert doctor["daemon_reachable"] is True

            code, devs_resp = http_json("GET", f"{base_url}/api/v2/devices")
            assert code == 200
            mac_dev = next((d for d in devs_resp["devices"] if d["id"] == DEVICE_ID), None)
            assert mac_dev is not None
            assert mac_dev["is_mock"] is False
            assert mac_dev["state"] == "ready"
            assert mac_dev["width"] > 0 and mac_dev["height"] > 0

            # 4. Drive isolated scratch window via CLI (`mgo --json`)
            _, cli_sess = run_cli(base_url, "sessions", "open", "--device", DEVICE_ID)
            cli_sid = cli_sess["session_id"]
            assert cli_sess["is_mock"] is False

            _, cli_obs = run_cli(base_url, "observe", "--session", cli_sid)
            assert cli_obs["is_mock"] is False
            assert cli_obs["width"] == mac_dev["width"] and cli_obs["height"] == mac_dev["height"]
            assert cli_obs.get("png_base64")
            cli_obs_summary = {
                "width": cli_obs["width"],
                "height": cli_obs["height"],
                "captured_at_ms": cli_obs["captured_at_ms"],
                "png_base64_len": len(cli_obs["png_base64"]),
                "is_mock": cli_obs["is_mock"],
            }

            tap_op = str(uuid.uuid4())
            _, cli_tap = run_cli(
                base_url, "action", "--session", cli_sid, "--operation-id", tap_op, "tap", str(cx), str(cy)
            )
            assert cli_tap["outcome"]["status"] == "sent"
            assert cli_tap["outcome"]["verified_effect"] == "confirmed"
            assert cli_tap["deduplicated"] is False
            assert wait_event(lambda evs: sum(1 for e in evs if e.get("event") == "mouse_down") >= 1)

            # Verify operation_id idempotency via CLI
            _, cli_tap_dup = run_cli(
                base_url, "action", "--session", cli_sid, "--operation-id", tap_op, "tap", str(cx), str(cy)
            )
            assert cli_tap_dup["deduplicated"] is True
            assert cli_tap_dup["outcome"] == cli_tap["outcome"]

            _, cli_text = run_cli(base_url, "action", "--session", cli_sid, "text", "mgo-a1-ok")
            assert cli_text["outcome"]["status"] == "sent"
            assert cli_text["outcome"]["verified_effect"] == "confirmed"
            assert wait_event(
                lambda evs: any(
                    e.get("event") == "key_down" and "mgo-a1-ok" in e.get("accumulated_text", "")
                    for e in evs
                )
            )

            # 5. Drive isolated scratch window via MCP (`mgo mcp` stdio JSON-RPC 2.0)
            mcp_proc = subprocess.Popen(
                [MGO_BIN, "--daemon-url", base_url, "mcp"],
                stdin=subprocess.PIPE,
                stdout=subprocess.PIPE,
                stderr=subprocess.DEVNULL,
                text=True,
            )
            assert mcp_proc.stdin is not None and mcp_proc.stdout is not None

            def mcp_rpc(req_id: int, method: str, params: dict) -> dict:
                assert mcp_proc.stdin is not None and mcp_proc.stdout is not None
                mcp_proc.stdin.write(
                    json.dumps({"jsonrpc": "2.0", "id": req_id, "method": method, "params": params}) + "\n"
                )
                mcp_proc.stdin.flush()
                line = mcp_proc.stdout.readline()
                if not line:
                    raise RuntimeError(f"mgo mcp closed stdout on {method}")
                return json.loads(line)

            def mcp_tool(req_id: int, name: str, arguments: dict) -> dict:
                resp = mcp_rpc(req_id, "tools/call", {"name": name, "arguments": arguments})
                res = resp["result"]
                if res.get("isError"):
                    raise RuntimeError(f"MCP tool {name} failed: {res}")
                return res["structuredContent"]

            init = mcp_rpc(1, "initialize", {})
            assert init["result"]["serverInfo"]["name"] == "mgo-mcp"
            tools = mcp_rpc(2, "tools/list", {})["result"]["tools"]
            assert len(tools) == 17

            mcp_devs = mcp_tool(3, "mgo_devices", {})["devices"]
            assert any(d["id"] == DEVICE_ID and not d["is_mock"] for d in mcp_devs)

            mcp_sess = mcp_tool(4, "mgo_open_session", {"device_id": DEVICE_ID})
            mcp_sid = mcp_sess["session_id"]

            mcp_obs_res = mcp_rpc(5, "tools/call", {"name": "mgo_observe", "arguments": {"session_id": mcp_sid}})["result"]
            assert not mcp_obs_res.get("isError"), f"mgo_observe failed: {mcp_obs_res}"
            assert any(
                c.get("type") == "image" and c.get("mimeType") == "image/png" and c.get("data")
                for c in mcp_obs_res.get("content", [])
                if isinstance(c, dict)
            ), f"expected native MCP image/png content block: {mcp_obs_res}"
            mcp_obs = mcp_obs_res["structuredContent"]
            assert (
                mcp_obs["is_mock"] is False
                and mcp_obs["width"] == mac_dev["width"]
                and mcp_obs.get("has_screenshot") is True
                and "png_base64" not in mcp_obs
            )

            mcp_acq = mcp_tool(6, "mgo_ai_acquire", {"session_id": mcp_sid, "actor": "mcp-a1-real"})
            mcp_lease = mcp_acq["owner"]["lease_id"]
            mcp_fence = mcp_acq["fence_epoch"]

            mcp_op = str(uuid.uuid4())
            mcp_tap = mcp_tool(
                7,
                "mgo_action",
                {
                    "session_id": mcp_sid,
                    "lease_id": mcp_lease,
                    "expected_fence_epoch": mcp_fence,
                    "operation_id": mcp_op,
                    "action": {"kind": "tap", "x": cx + 10, "y": cy},
                },
            )
            assert mcp_tap["outcome"]["status"] == "sent"
            assert mcp_tap["outcome"]["verified_effect"] == "confirmed"
            assert mcp_tap["deduplicated"] is False

            mcp_tap_dup = mcp_tool(
                8,
                "mgo_action",
                {
                    "session_id": mcp_sid,
                    "lease_id": mcp_lease,
                    "expected_fence_epoch": mcp_fence,
                    "operation_id": mcp_op,
                    "action": {"kind": "tap", "x": cx + 10, "y": cy},
                },
            )
            assert mcp_tap_dup["deduplicated"] is True

            mcp_text = mcp_tool(
                9,
                "mgo_action",
                {
                    "session_id": mcp_sid,
                    "lease_id": mcp_lease,
                    "expected_fence_epoch": mcp_fence,
                    "action": {"kind": "text", "text": "+mcp"},
                },
            )
            assert mcp_text["outcome"]["status"] == "sent"
            assert mcp_text["outcome"]["verified_effect"] == "confirmed"
            assert wait_event(
                lambda evs: any(
                    e.get("event") == "key_down" and "mgo-a1-ok+mcp" in e.get("accumulated_text", "")
                    for e in evs
                )
            )

            # 6. Cross-session 0ms human preemption: human/takeover on cli_sid (S1) blocks MCP AI on mcp_sid (S2)
            pre_s2_code, pre_s2 = http_json("GET", f"{base_url}/api/v2/sessions/{mcp_sid}")
            assert pre_s2_code == 200
            _, taken = run_cli(base_url, "takeover", "--session", cli_sid, "--reason", "a1_owner_takeover")
            assert taken["owner"]["kind"] == "human"

            post_s2_code, post_s2 = http_json("GET", f"{base_url}/api/v2/sessions/{mcp_sid}")
            assert post_s2_code == 200
            assert post_s2["owner"]["kind"] == "human"
            assert post_s2["fence_epoch"] > pre_s2["fence_epoch"]

            blk_code, blk_body = http_json(
                "POST",
                f"{base_url}/api/v2/sessions/{mcp_sid}/ai/action",
                {
                    "lease_id": mcp_lease,
                    "expected_fence_epoch": mcp_fence,
                    "operation_id": str(uuid.uuid4()),
                    "action": {"kind": "tap", "x": cx, "y": cy},
                },
            )
            assert blk_code == 409 and blk_body["code"] == "HUMAN_CONTROL_ACTIVE"

            _, released = run_cli(base_url, "release", "--session", cli_sid)
            assert released["owner"]["kind"] == "idle"
            rel_s2_code, rel_s2 = http_json("GET", f"{base_url}/api/v2/sessions/{mcp_sid}")
            assert rel_s2_code == 200 and rel_s2["owner"]["kind"] == "idle"

            # 7. Audit check (coverage_complete=true, redacted, all is_mock=false)
            _, audit = run_cli(base_url, "audit", "--limit", "100")
            assert audit["coverage_complete"] is True
            assert audit["total_entries"] >= 10
            audit_raw = json.dumps(audit)
            assert "mgo-a1-ok" not in audit_raw and "+mcp" not in audit_raw
            assert all(not e["is_mock"] for e in audit["entries"])

            # Close sessions
            run_cli(base_url, "sessions", "close", "--session", cli_sid)
            run_cli(base_url, "sessions", "close", "--session", mcp_sid)

            with events_lock:
                evs = list(scratch_events)
            mouse_downs = [e for e in evs if e.get("event") == "mouse_down"]
            key_downs = [e for e in evs if e.get("event") == "key_down"]
            final_text = key_downs[-1]["accumulated_text"] if key_downs else ""

            summary = {
                "passed": True,
                "is_mock": False,
                "device_id": DEVICE_ID,
                "daemon_url": base_url,
                "doctor": doctor,
                "device_descriptor": mac_dev,
                "cli": {
                    "observe": cli_obs_summary,
                    "tap_effect": cli_tap["outcome"]["verified_effect"],
                    "tap_cluster_pixels": cli_tap["outcome"]["evidence"]["cluster_pixels"],
                    "tap_idempotent_dedup": cli_tap_dup["deduplicated"],
                    "text_effect": cli_text["outcome"]["verified_effect"],
                    "text_cluster_pixels": cli_text["outcome"]["evidence"]["cluster_pixels"],
                },
                "mcp": {
                    "tools_count": len(tools),
                    "tap_effect": mcp_tap["outcome"]["verified_effect"],
                    "tap_cluster_pixels": mcp_tap["outcome"]["evidence"]["cluster_pixels"],
                    "tap_idempotent_dedup": mcp_tap_dup["deduplicated"],
                    "text_effect": mcp_text["outcome"]["verified_effect"],
                    "text_cluster_pixels": mcp_text["outcome"]["evidence"]["cluster_pixels"],
                },
                "preemption": {
                    "s1_fence_after_takeover": taken["fence_epoch"],
                    "s2_fence_before": pre_s2["fence_epoch"],
                    "s2_fence_after": post_s2["fence_epoch"],
                    "s2_blocked_code": blk_body["code"],
                    "s1_released_owner": released["owner"]["kind"],
                    "s2_released_owner": rel_s2["owner"]["kind"],
                },
                "audit": {
                    "total_entries": audit["total_entries"],
                    "coverage_complete": audit["coverage_complete"],
                    "redacted_free_text": True,
                    "all_is_mock_false": True,
                },
                "scratch_window": {
                    "cg_rect": ready["cg_rect"],
                    "center": ready["center"],
                    "mouse_down_count": len(mouse_downs),
                    "mouse_down_points": [[e["cg_x"], e["cg_y"]] for e in mouse_downs],
                    "key_down_count": len(key_downs),
                    "received_text": final_text,
                },
            }
            print(json.dumps(summary, indent=2))
            return 0
        finally:
            if mcp_proc is not None:
                try:
                    if mcp_proc.stdin:
                        mcp_proc.stdin.close()
                    mcp_proc.wait(timeout=3)
                except Exception:
                    mcp_proc.kill()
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
