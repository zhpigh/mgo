#!/usr/bin/env python3
"""Loopback-only helpers for deterministic mock contract tests."""
from __future__ import annotations

import contextlib
import json
import os
import socket
import subprocess
import tempfile
import time
import urllib.error
import urllib.request
from pathlib import Path

ROOT = Path(__file__).resolve().parents[2]
DAEMON = ROOT / "target/debug/mgo-daemon"
CLI = ROOT / "target/debug/mgo-cli"
MCP = ROOT / "target/debug/mgo-mcp"


def free_port() -> int:
    with socket.socket() as sock:
        sock.bind(("127.0.0.1", 0))
        return sock.getsockname()[1]


def wait_tcp(port: int, proc: subprocess.Popen, timeout: float = 5.0) -> None:
    deadline = time.monotonic() + timeout
    while time.monotonic() < deadline:
        if proc.poll() is not None:
            stderr = proc.stderr.read().decode() if proc.stderr else ""
            raise RuntimeError(f"daemon exited {proc.returncode}: {stderr}")
        try:
            with socket.create_connection(("127.0.0.1", port), timeout=0.2):
                return
        except OSError:
            time.sleep(0.01)
    raise TimeoutError(f"daemon did not listen on {port}")


def rpc(port: int, request: dict, timeout: float = 4.0) -> dict:
    with socket.create_connection(("127.0.0.1", port), timeout=timeout) as sock:
        sock.settimeout(timeout)
        sock.sendall((json.dumps(request) + "\n").encode())
        with sock.makefile("rb") as stream:
            line = stream.readline()
    if not line:
        raise RuntimeError("daemon closed without a response")
    return json.loads(line)


class Daemon:
    def __init__(self, *, http: bool = False, extra_args=(), env=None):
        self.port = free_port()
        self.http_port = free_port() if http else None
        args = [str(DAEMON), f"127.0.0.1:{self.port}", *extra_args]
        if self.http_port is not None:
            args.extend(["--http", f"127.0.0.1:{self.http_port}"])
        self.proc = subprocess.Popen(
            args,
            cwd=ROOT,
            env=env,
            stdout=subprocess.DEVNULL,
            stderr=subprocess.PIPE,
        )
        wait_tcp(self.port, self.proc)

    def rpc(self, request: dict, timeout: float = 4.0) -> dict:
        return rpc(self.port, request, timeout)

    def http(self, path: str, *, body=None, method=None, timeout: float = 4.0):
        url = f"http://127.0.0.1:{self.http_port}{path}"
        data = None if body is None else body if isinstance(body, bytes) else json.dumps(body).encode()
        request = urllib.request.Request(
            url,
            data=data,
            method=method,
            headers={"Content-Type": "application/json"} if data is not None else {},
        )
        opener = urllib.request.build_opener(urllib.request.ProxyHandler({}))
        with opener.open(request, timeout=timeout) as response:
            payload = response.read()
            content_type = response.headers.get("Content-Type", "")
        if "application/json" in content_type:
            return json.loads(payload)
        return payload.decode()

    def stop(self) -> str:
        if self.proc.poll() is None:
            self.proc.terminate()
        try:
            _, stderr = self.proc.communicate(timeout=3)
        except subprocess.TimeoutExpired:
            self.proc.kill()
            _, stderr = self.proc.communicate(timeout=3)
        return stderr.decode()

    def __enter__(self):
        return self

    def __exit__(self, exc_type, exc, tb):
        self.stop()


@contextlib.contextmanager
def fake_real_transport_env():
    """Put marker-writing adb/scrcpy shims first; mock mode must never invoke them."""
    with tempfile.TemporaryDirectory(prefix="mgo-contract-") as tmp:
        root = Path(tmp)
        marker = root / "real-transport-invoked"
        for name in ("adb", "scrcpy"):
            script = root / name
            script.write_text(
                "#!/bin/sh\n"
                "printf 'invoked\\n' >> \"$MGO_REAL_TRANSPORT_MARKER\"\n"
                "exit 99\n"
            )
            script.chmod(0o755)
        env = os.environ.copy()
        env["PATH"] = str(root) + os.pathsep + env.get("PATH", "")
        env["MGO_REAL_TRANSPORT_MARKER"] = str(marker)
        env["PYTHONDONTWRITEBYTECODE"] = "1"
        yield env, marker


def acquire(daemon: Daemon, ttl_ms: int = 30_000, actor: str = "contract-test") -> dict:
    response = daemon.rpc(
        {
            "op": "acquire_lease",
            "device_id": "local",
            "ttl_ms": ttl_ms,
            "actor_id": actor,
        }
    )
    assert response["ok"], response
    return response["data"]


def execute(daemon: Daemon, lease: dict, action: dict, timeout_ms: int = 1000) -> dict:
    return daemon.rpc(
        {
            "op": "execute",
            "device_id": "local",
            "lease_id": lease["lease_id"],
            "fence": lease["fence"],
            "session_id": lease["session_id"],
            "action": action,
            "timeout_ms": timeout_ms,
        }
    )


def error_code(response: dict) -> str:
    assert not response["ok"], response
    return response["data"]["error"]["code"]
