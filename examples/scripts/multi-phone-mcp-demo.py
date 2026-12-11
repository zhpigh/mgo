#!/usr/bin/env python3
# SPDX-License-Identifier: Apache-2.0
"""Unified multi-phone AI Harness MCP demo script (zero external dependencies).

Demonstrates an end-to-end multi-device AI Harness workflow strictly through
`mgo mcp` (stdio JSON-RPC 2.0 17-tool interface):
  1. Runs `mgo doctor --json` preflight check.
  2. Spawns an isolated loopback `mgo daemon --mock --mock-devices 3` (with `--mock`)
     or connects to a running daemon (`--daemon-url` for real USB/Wi-Fi/paired devices).
  3. Discovers devices, opens independent sessions for 3 devices, observes frames,
     and acquires independent AI control leases.
  4. Triggers 0ms `mgo_human_takeover` on device #1, then executes `mgo_action`
     concurrently across all 3 devices:
       - Device #1 fails closed with `HUMAN_CONTROL_ACTIVE`
       - Devices #2 and #3 succeed concurrently without blocking
  5. Releases device #1 (`mgo_human_release`), resumes AI control on device #1,
     inspects redacted `mgo_audit` trails (`coverage_complete == true`), and
     cleanly closes all sessions and spawned processes.

Usage:
  python3 examples/scripts/multi-phone-mcp-demo.py --mock
  python3 examples/scripts/multi-phone-mcp-demo.py --daemon-url http://127.0.0.1:17320
"""

from __future__ import annotations

import argparse
import concurrent.futures
import json
import os
import shutil
import socket
import subprocess
import sys
import tempfile
import time
import urllib.error
import urllib.request
from pathlib import Path
from typing import Any


class McpClient:
    """Minimal zero-dependency stdio JSON-RPC 2.0 client for `mgo mcp`."""

    def __init__(self, mgo_bin: str, daemon_url: str) -> None:
        self._next_id = 1
        self._proc = subprocess.Popen(
            [mgo_bin, "--daemon-url", daemon_url, "mcp"],
            stdin=subprocess.PIPE,
            stdout=subprocess.PIPE,
            stderr=subprocess.PIPE,
            text=True,
            encoding="utf-8",
        )
        assert self._proc.stdin is not None and self._proc.stdout is not None

    def __enter__(self) -> "McpClient":
        try:
            init = self.rpc("initialize", {})
            server_name = init.get("result", {}).get("serverInfo", {}).get("name")
            if server_name != "mgo-mcp":
                raise RuntimeError(f"unexpected MCP serverInfo: {init}")
            return self
        except BaseException:
            self.close()
            raise

    def __exit__(self, _exc_type: Any, _exc: Any, _tb: Any) -> None:
        self.close()

    def close(self) -> None:
        if self._proc.poll() is not None:
            return
        try:
            if self._proc.stdin is not None and not self._proc.stdin.closed:
                self._proc.stdin.close()
            self._proc.wait(timeout=5)
        except Exception:
            self._proc.kill()
            self._proc.wait(timeout=5)

    def rpc(self, method: str, params: dict[str, Any]) -> dict[str, Any]:
        req_id = self._next_id
        self._next_id += 1
        assert self._proc.stdin is not None and self._proc.stdout is not None
        payload = json.dumps({"jsonrpc": "2.0", "id": req_id, "method": method, "params": params})
        self._proc.stdin.write(payload + "\n")
        self._proc.stdin.flush()
        line = self._proc.stdout.readline()
        if not line:
            err_tail = ""
            if self._proc.stderr is not None:
                try:
                    err_tail = self._proc.stderr.read()
                except Exception:
                    err_tail = ""
            raise RuntimeError(f"mgo mcp closed stdout on {method}: {err_tail.strip()}")
        resp = json.loads(line)
        if resp.get("id") != req_id:
            raise RuntimeError(f"JSON-RPC id mismatch: expected {req_id}, got {resp.get('id')}")
        return resp

    def call_tool_raw(self, name: str, arguments: dict[str, Any]) -> dict[str, Any]:
        resp = self.rpc("tools/call", {"name": name, "arguments": arguments})
        if "error" in resp and resp["error"] is not None:
            raise RuntimeError(f"JSON-RPC error on {name}: {resp['error']}")
        return resp.get("result", {})

    def call_tool(self, name: str, arguments: dict[str, Any]) -> dict[str, Any]:
        result = self.call_tool_raw(name, arguments)
        if result.get("isError"):
            raise RuntimeError(f"MCP tool {name} returned error: {result}")
        return result["structuredContent"]


def resolve_mgo_binary(explicit: str | None) -> str:
    if explicit:
        return explicit
    env_bin = os.environ.get("MGO_BIN")
    if env_bin:
        return env_bin

    repo_root = Path(__file__).resolve().parents[2]
    exe = "mgo.exe" if os.name == "nt" else "mgo"
    for candidate in (
        repo_root / "target" / "debug" / exe,
        repo_root / "target" / "release" / exe,
    ):
        if candidate.is_file() and os.access(candidate, os.X_OK):
            return str(candidate)

    found = shutil.which("mgo")
    if found:
        return found
    raise FileNotFoundError(
        "mgo binary not found. Build with `cargo build -p mgo-cli` or pass --mgo-bin / MGO_BIN."
    )


def pick_free_loopback_port() -> int:
    with socket.socket(socket.AF_INET, socket.SOCK_STREAM) as sock:
        sock.bind(("127.0.0.1", 0))
        return int(sock.getsockname()[1])


def http_request_no_proxy(method: str, url: str, timeout: float = 3.0) -> tuple[int, str]:
    opener = urllib.request.build_opener(urllib.request.ProxyHandler({}))
    req = urllib.request.Request(url, method=method)
    try:
        with opener.open(req, timeout=timeout) as resp:
            return int(resp.status), resp.read().decode("utf-8", errors="replace")
    except urllib.error.HTTPError as exc:
        body = exc.read().decode("utf-8", errors="replace")
        return int(exc.code), body


def wait_for_daemon_health(daemon_url: str, timeout_s: float = 10.0) -> dict[str, Any]:
    deadline = time.monotonic() + timeout_s
    health_url = f"{daemon_url.rstrip('/')}/api/v2/health"
    last_err = "daemon did not respond"
    while time.monotonic() < deadline:
        try:
            status, body = http_request_no_proxy("GET", health_url, timeout=1.0)
            if 200 <= status < 300:
                return json.loads(body)
            last_err = f"HTTP {status}: {body}"
        except Exception as exc:
            last_err = str(exc)
        time.sleep(0.1)
    raise RuntimeError(f"timed out waiting for {health_url}: {last_err}")


def run_doctor_preflight(mgo_bin: str, daemon_url: str) -> dict[str, Any]:
    # Capture via temp files rather than PIPE so a background helper spawned
    # during device probing (e.g. `adb.exe fork-server` on Windows) cannot keep
    # an inherited stdout/stderr pipe handle open past `mgo doctor` exit.
    with tempfile.TemporaryFile(mode="w+b") as out_f, tempfile.TemporaryFile(mode="w+b") as err_f:
        proc = subprocess.run(
            [mgo_bin, "--daemon-url", daemon_url, "doctor", "--json"],
            stdout=out_f,
            stderr=err_f,
            timeout=20,
            check=False,
        )
        out_f.seek(0)
        err_f.seek(0)
        stdout_text = out_f.read().decode("utf-8", errors="replace")
        stderr_text = err_f.read().decode("utf-8", errors="replace")
    if proc.returncode != 0:
        raise RuntimeError(
            f"mgo doctor --json failed (exit {proc.returncode}): {stderr_text.strip() or stdout_text.strip()}"
        )
    report = json.loads(stdout_text)
    checks = report.get("checks", [])
    summary = {
        "ok": sum(1 for c in checks if c.get("status") == "ok"),
        "warn": sum(1 for c in checks if c.get("status") == "warn"),
        "missing": sum(1 for c in checks if c.get("status") == "missing"),
        "total": len(checks),
    }
    return {
        "os": report.get("host", {}).get("os"),
        "arch": report.get("host", {}).get("arch"),
        "checks_summary": summary,
    }


def select_target_devices(devices: list[dict[str, Any]], count: int) -> list[dict[str, Any]]:
    ready = [d for d in devices if d.get("state") == "ready"]
    phones = [
        d for d in ready
        if d.get("target_kind") in ("attached_phone", "local_mobile", "paired_remote")
    ]
    selected = phones[:count]
    if len(selected) < count:
        seen = {d["id"] for d in selected}
        for dev in ready:
            if dev["id"] not in seen:
                selected.append(dev)
                seen.add(dev["id"])
            if len(selected) >= count:
                break
    if len(selected) < count:
        raise RuntimeError(
            f"need at least {count} ready devices, found {len(selected)}: {[d.get('id') for d in ready]}"
        )
    return selected[:count]


def close_session_best_effort(daemon_url: str, session_id: str) -> bool:
    try:
        status, _ = http_request_no_proxy(
            "DELETE", f"{daemon_url.rstrip('/')}/api/v2/sessions/{session_id}", timeout=3.0
        )
        return 200 <= status < 300
    except Exception:
        return False


def main() -> int:
    parser = argparse.ArgumentParser(
        description="Unified multi-phone AI Harness MCP demo (strictly via stdio JSON-RPC 2.0 `mgo mcp`)."
    )
    parser.add_argument(
        "--mock",
        action="store_true",
        help="Spawn an isolated loopback `mgo daemon --mock --mock-devices <N>` for self-contained verification.",
    )
    parser.add_argument(
        "--mock-devices",
        type=int,
        default=3,
        help="Number of synthetic mock devices when --mock is enabled (default: 3).",
    )
    parser.add_argument(
        "--devices",
        type=int,
        default=3,
        help="Number of independent devices to drive concurrently (default: 3).",
    )
    parser.add_argument(
        "--daemon-url",
        default="http://127.0.0.1:17320",
        help="Existing daemon URL for real devices (ignored when --mock is passed).",
    )
    parser.add_argument(
        "--mgo-bin",
        default=None,
        help="Explicit path to the `mgo` binary (default: $MGO_BIN, ./target/{debug,release}/mgo, or PATH).",
    )
    args = parser.parse_args()

    if args.devices < 3:
        raise SystemExit("--devices must be >= 3 to demonstrate 1 human-preempted + 2 concurrent AI devices")

    mgo_bin = resolve_mgo_binary(args.mgo_bin)
    daemon_proc: subprocess.Popen[str] | None = None
    opened_sessions: list[dict[str, Any]] = []
    daemon_url = args.daemon_url.rstrip("/")

    try:
        # Step 1: Preflight `mgo doctor --json`
        doctor_summary = run_doctor_preflight(mgo_bin, daemon_url)

        # Step 2: Spawn mock daemon (3 devices) or verify existing daemon
        if args.mock:
            port = pick_free_loopback_port()
            bind_addr = f"127.0.0.1:{port}"
            daemon_url = f"http://{bind_addr}"
            mock_count = max(args.mock_devices, args.devices)
            daemon_proc = subprocess.Popen(
                [
                    mgo_bin,
                    "daemon",
                    "--mock",
                    "--mock-devices",
                    str(mock_count),
                    "--bind",
                    bind_addr,
                    "--no-lan-discovery",
                ],
                stdout=subprocess.DEVNULL,
                stderr=subprocess.DEVNULL,
                text=True,
                encoding="utf-8",
            )
            wait_for_daemon_health(daemon_url, timeout_s=10.0)
        else:
            wait_for_daemon_health(daemon_url, timeout_s=5.0)

        # Step 3: Drive everything strictly via `mgo mcp` (stdio JSON-RPC 2.0 17 tools)
        with McpClient(mgo_bin, daemon_url) as mcp:
            tools = mcp.rpc("tools/list", {})["result"]["tools"]
            assert len(tools) == 17, f"expected 17 MCP tools, got {len(tools)}"
            tool_names = [t["name"] for t in tools]

            # Discover devices & open 3 independent sessions
            all_devices = mcp.call_tool("mgo_devices", {})["devices"]
            targets = select_target_devices(all_devices, args.devices)

            for idx, dev in enumerate(targets):
                sess = mcp.call_tool("mgo_open_session", {"device_id": dev["id"]})
                sid = sess["session_id"]
                obs_raw = mcp.call_tool_raw("mgo_observe", {"session_id": sid})
                assert not obs_raw.get("isError"), f"mgo_observe failed on {dev['id']}: {obs_raw}"
                obs_content = obs_raw.get("content", [])
                img_blocks = [
                    c for c in obs_content
                    if isinstance(c, dict)
                    and c.get("type") == "image"
                    and c.get("mimeType") == "image/png"
                    and c.get("data")
                ]
                assert len(img_blocks) == 1, (
                    f"expected native MCP image/png content block on {dev['id']}: {obs_content}"
                )
                text_blocks = [
                    c for c in obs_content
                    if isinstance(c, dict) and c.get("type") == "text"
                ]
                assert len(text_blocks) == 1 and "png_base64" not in text_blocks[0].get("text", ""), (
                    f"mgo_observe text block must omit png_base64 on {dev['id']}"
                )
                obs = obs_raw["structuredContent"]
                assert (
                    obs["width"] > 0
                    and obs["height"] > 0
                    and obs.get("has_screenshot") is True
                    and "png_base64" not in obs
                ), f"invalid observe snapshot on {dev['id']}: {obs}"
                acq = mcp.call_tool(
                    "mgo_ai_acquire",
                    {"session_id": sid, "actor": f"ai-harness-worker-{idx + 1}"},
                )
                assert acq["owner"]["kind"] == "ai"
                opened_sessions.append(
                    {
                        "index": idx + 1,
                        "device_id": dev["id"],
                        "target_kind": dev.get("target_kind"),
                        "session_id": sid,
                        "lease_id": acq["owner"]["lease_id"],
                        "fence_epoch": acq["fence_epoch"],
                        "observe_size": [obs["width"], obs["height"]],
                    }
                )

            dev1, dev2, dev3 = opened_sessions[0], opened_sessions[1], opened_sessions[2]

            # Step 4: Trigger 0ms human takeover on device #1
            taken = mcp.call_tool(
                "mgo_human_takeover",
                {"session_id": dev1["session_id"], "reason": "multi_phone_human_priority"},
            )
            assert taken["owner"]["kind"] == "human", f"expected human owner on device #1: {taken}"
            assert taken["fence_epoch"] > dev1["fence_epoch"], (
                f"expected fence_epoch bump on device #1: {taken}"
            )
            takeover_fence = taken["fence_epoch"]

            # Step 5: Concurrent AI actions across all 3 devices via independent `mgo mcp` workers
            def run_concurrent_action(entry: dict[str, Any], expect_human_block: bool) -> dict[str, Any]:
                t0 = time.monotonic()
                with McpClient(mgo_bin, daemon_url) as worker_mcp:
                    raw = worker_mcp.call_tool_raw(
                        "mgo_action",
                        {
                            "session_id": entry["session_id"],
                            "lease_id": entry["lease_id"],
                            "expected_fence_epoch": entry["fence_epoch"],
                            "action": {"kind": "tap", "x": 140 + entry["index"] * 10, "y": 220},
                        },
                    )
                    elapsed_ms = round((time.monotonic() - t0) * 1000.0, 2)
                    if expect_human_block:
                        err_text = " ".join(
                            c.get("text", "") for c in raw.get("content", []) if isinstance(c, dict)
                        )
                        assert raw.get("isError") is True, (
                            f"expected device #1 AI action to fail closed, got {raw}"
                        )
                        assert "HUMAN_CONTROL_ACTIVE" in err_text, (
                            f"expected HUMAN_CONTROL_ACTIVE on device #1, got: {err_text}"
                        )
                        status_check = worker_mcp.call_tool(
                            "mgo_session_status", {"session_id": entry["session_id"]}
                        )
                        assert status_check["owner"]["kind"] == "human"
                        return {
                            "device_id": entry["device_id"],
                            "session_id": entry["session_id"],
                            "blocked": True,
                            "error_code": "HUMAN_CONTROL_ACTIVE",
                            "owner_after": status_check["owner"]["kind"],
                            "elapsed_ms": elapsed_ms,
                        }
                    else:
                        assert not raw.get("isError"), (
                            f"device #{entry['index']} AI action unexpectedly failed: {raw}"
                        )
                        sc = raw["structuredContent"]
                        assert sc["outcome"]["status"] == "sent", f"unexpected outcome: {sc}"
                        assert sc["outcome"]["verified_effect"] == "confirmed", f"unexpected effect: {sc}"
                        return {
                            "device_id": entry["device_id"],
                            "session_id": entry["session_id"],
                            "blocked": False,
                            "status": sc["outcome"]["status"],
                            "verified_effect": sc["outcome"]["verified_effect"],
                            "fence_epoch": sc["fence_epoch"],
                            "elapsed_ms": elapsed_ms,
                        }

            with concurrent.futures.ThreadPoolExecutor(max_workers=3) as pool:
                f1 = pool.submit(run_concurrent_action, dev1, True)
                f2 = pool.submit(run_concurrent_action, dev2, False)
                f3 = pool.submit(run_concurrent_action, dev3, False)
                concurrent_results = [f1.result(), f2.result(), f3.result()]

            # Step 6: Explicitly release device #1 & resume AI control on device #1
            released = mcp.call_tool("mgo_human_release", {"session_id": dev1["session_id"]})
            assert released["owner"]["kind"] == "idle", f"expected idle after release: {released}"

            resumed_acq = mcp.call_tool(
                "mgo_ai_acquire",
                {"session_id": dev1["session_id"], "actor": "ai-harness-worker-1-resumed"},
            )
            assert resumed_acq["owner"]["kind"] == "ai"
            assert resumed_acq["fence_epoch"] > takeover_fence

            resumed_act = mcp.call_tool(
                "mgo_action",
                {
                    "session_id": dev1["session_id"],
                    "lease_id": resumed_acq["owner"]["lease_id"],
                    "expected_fence_epoch": resumed_acq["fence_epoch"],
                    "action": {"kind": "tap", "x": 180, "y": 260},
                },
            )
            assert resumed_act["outcome"]["status"] == "sent"
            assert resumed_act["outcome"]["verified_effect"] == "confirmed"

            # Step 7: Read redacted audit trails across all 3 sessions
            audits: list[dict[str, Any]] = []
            for entry in opened_sessions:
                audit = mcp.call_tool(
                    "mgo_audit", {"session_id": entry["session_id"], "limit": 50}
                )
                assert audit["coverage_complete"] is True, f"incomplete audit on {entry['device_id']}"
                assert audit["total_entries"] > 0, f"empty audit on {entry['device_id']}"
                audits.append(
                    {
                        "device_id": entry["device_id"],
                        "session_id": entry["session_id"],
                        "total_entries": audit["total_entries"],
                        "coverage_complete": audit["coverage_complete"],
                    }
                )

        # Step 8: Cleanly close all opened sessions
        closed_count = 0
        for entry in opened_sessions:
            if close_session_best_effort(daemon_url, entry["session_id"]):
                closed_count += 1
        assert closed_count == len(opened_sessions), (
            f"expected {len(opened_sessions)} closed sessions, closed {closed_count}"
        )
        opened_sessions.clear()

        summary = {
            "ok": True,
            "mode": "mock" if args.mock else "external",
            "daemon_url": daemon_url,
            "doctor_preflight": doctor_summary,
            "mcp_tool_count": len(tool_names),
            "devices_tested": [r["device_id"] for r in concurrent_results],
            "device1_takeover_fence_epoch": takeover_fence,
            "concurrent_isolation": concurrent_results,
            "device1_resumed_ai": {
                "device_id": dev1["device_id"],
                "fence_epoch": resumed_acq["fence_epoch"],
                "status": resumed_act["outcome"]["status"],
                "verified_effect": resumed_act["outcome"]["verified_effect"],
            },
            "audits": audits,
            "sessions_closed": closed_count,
        }
        print(json.dumps(summary, indent=2))
        return 0
    finally:
        for entry in opened_sessions:
            close_session_best_effort(daemon_url, entry["session_id"])
        if daemon_proc is not None and daemon_proc.poll() is None:
            daemon_proc.terminate()
            try:
                daemon_proc.wait(timeout=5)
            except subprocess.TimeoutExpired:
                daemon_proc.kill()
                daemon_proc.wait(timeout=5)


if __name__ == "__main__":
    sys.exit(main())
