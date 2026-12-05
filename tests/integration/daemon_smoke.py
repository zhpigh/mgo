#!/usr/bin/env python3
"""Safe loopback-only mock smoke test. Never talks to ADB or real devices."""
import json
import socket
import subprocess
import sys
import time
from pathlib import Path

ROOT = Path(__file__).resolve().parents[2]


def rpc(sock_file, request):
    sock_file.write((json.dumps(request) + "\n").encode())
    sock_file.flush()
    return json.loads(sock_file.readline())


def main():
    listener = socket.socket()
    listener.bind(("127.0.0.1", 0))
    port = listener.getsockname()[1]
    listener.close()
    proc = subprocess.Popen(
        [str(ROOT / "target/debug/mgo-daemon"), f"127.0.0.1:{port}"],
        cwd=ROOT,
        stdout=subprocess.DEVNULL,
        stderr=subprocess.PIPE,
    )
    try:
        deadline = time.monotonic() + 5
        while True:
            try:
                conn = socket.create_connection(("127.0.0.1", port), timeout=1)
                break
            except OSError:
                if proc.poll() is not None:
                    raise RuntimeError(proc.stderr.read().decode())
                if time.monotonic() > deadline:
                    raise TimeoutError("daemon did not listen")
                time.sleep(0.02)
        with conn, conn.makefile("rwb") as stream:
            devices = rpc(stream, {"op": "list_devices"})
            assert devices["ok"] and devices["data"]["devices"][0]["id"] == "local"
            lease = rpc(stream, {"op": "acquire_lease", "device_id": "local", "ttl_ms": 5000, "actor_id": "smoke"})
            assert lease["ok"], lease
            fence = lease["data"]["fence"]
            action = rpc(stream, {"op": "execute", "lease_id": fence, "fence": fence, "action": {"action": "tap", "params": {"x": 10, "y": 20}}})
            assert action["ok"] and "executed" in action["data"], action
            takeover = rpc(stream, {"op": "take_over", "device_id": "local"})
            assert takeover["ok"] and takeover["data"]["owner"] == "human"
            late = rpc(stream, {"op": "execute", "lease_id": fence, "fence": fence, "action": {"tap": {"x": 10, "y": 20}}})
            assert not late["ok"], late
        print("integration smoke: loopback, lease acquisition, takeover and late-action rejection passed")
    finally:
        proc.terminate()
        try:
            proc.wait(timeout=3)
        except subprocess.TimeoutExpired:
            proc.kill()
            proc.wait()


if __name__ == "__main__":
    try:
        main()
    except Exception as exc:
        print(f"integration smoke FAILED: {exc}", file=sys.stderr)
        raise
