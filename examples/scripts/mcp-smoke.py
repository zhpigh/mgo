#!/usr/bin/env python3
"""Zero-dependency Python 3 smoke client for `mgo mcp` (stdio JSON-RPC 2.0).

Drives any discovered target (attached phone, local desktop, or paired remote)
through the exact same 17-tool MCP interface.

Usage:
  python3 examples/scripts/mcp-smoke.py [device_id] [daemon_url]
  MGO_BIN=./target/debug/mgo python3 examples/scripts/mcp-smoke.py mock-desktop-01 http://127.0.0.1:17320
"""

import json
import os
import subprocess
import sys

DEVICE_ID = sys.argv[1] if len(sys.argv) > 1 else "mock-android-01"
DAEMON_URL = sys.argv[2] if len(sys.argv) > 2 else "http://127.0.0.1:17320"
MGO_BIN = os.environ.get("MGO_BIN", "mgo")

proc = subprocess.Popen(
    [MGO_BIN, "--daemon-url", DAEMON_URL, "mcp"],
    stdin=subprocess.PIPE,
    stdout=subprocess.PIPE,
    text=True,
)
assert proc.stdin is not None and proc.stdout is not None


def rpc(req_id: int, method: str, params: dict) -> dict:
    proc.stdin.write(json.dumps({"jsonrpc": "2.0", "id": req_id, "method": method, "params": params}) + "\n")
    proc.stdin.flush()
    line = proc.stdout.readline()
    if not line:
        raise RuntimeError(f"mgo mcp closed stdout on {method}")
    return json.loads(line)


def call_tool(req_id: int, name: str, arguments: dict) -> dict:
    resp = rpc(req_id, "tools/call", {"name": name, "arguments": arguments})
    result = resp.get("result", {})
    if result.get("isError"):
        raise RuntimeError(f"tool {name} returned error: {result}")
    return result["structuredContent"]


try:
    init = rpc(1, "initialize", {})
    assert init["result"]["serverInfo"]["name"] == "mgo-mcp"

    tools = rpc(2, "tools/list", {})["result"]["tools"]
    assert len(tools) == 17, f"expected 17 MCP tools, got {len(tools)}"

    devs = call_tool(3, "mgo_devices", {})["devices"]
    assert any(d["id"] == DEVICE_ID for d in devs), f"{DEVICE_ID} not found in {[d['id'] for d in devs]}"

    sess = call_tool(4, "mgo_open_session", {"device_id": DEVICE_ID})
    sid = sess["session_id"]

    obs_res = rpc(5, "tools/call", {"name": "mgo_observe", "arguments": {"session_id": sid}})["result"]
    assert not obs_res.get("isError"), f"mgo_observe failed: {obs_res}"
    obs_content = obs_res.get("content", [])
    assert any(
        c.get("type") == "image" and c.get("mimeType") == "image/png" and c.get("data")
        for c in obs_content
        if isinstance(c, dict)
    ), f"expected native MCP image/png content block: {obs_content}"
    obs = obs_res["structuredContent"]
    assert obs["width"] > 0 and obs.get("has_screenshot") is True and "png_base64" not in obs

    acq = call_tool(6, "mgo_ai_acquire", {"session_id": sid, "actor": "mcp-smoke-py"})
    act = call_tool(7, "mgo_action", {
        "session_id": sid,
        "lease_id": acq["owner"]["lease_id"],
        "expected_fence_epoch": acq["fence_epoch"],
        "action": {"kind": "tap", "x": 160, "y": 200},
    })
    assert act["outcome"]["status"] == "sent"
    assert act["outcome"]["verified_effect"] == "confirmed"

    taken = call_tool(8, "mgo_human_takeover", {"session_id": sid, "reason": "mcp_py_smoke"})
    assert taken["owner"]["kind"] == "human"

    released = call_tool(9, "mgo_human_release", {"session_id": sid})
    assert released["owner"]["kind"] == "idle"

    audit = call_tool(10, "mgo_audit", {"session_id": sid, "limit": 20})
    assert audit["coverage_complete"] is True

    metrics = call_tool(11, "mgo_metrics", {})
    assert metrics["active_sessions"] >= 1 and isinstance(metrics["uptime_ms"], int)

    print(
        f"OK: mcp-smoke.py drove {DEVICE_ID} via 17-tool mgo mcp "
        f"(effect={act['outcome']['verified_effect']}, audit_entries={audit['total_entries']})"
    )
finally:
    proc.stdin.close()
    proc.wait(timeout=5)
