#!/usr/bin/env python3
"""Exact daemon stdio contract: no TCP bind and protocol-only stdout.

Ported from the Phase 0 gate (commit 14e8aa515576ec56b869f790c0e5b23d538f0f1f).
The Phase 1 daemon keeps the same stdio transport contract: no listener is
bound, stdout carries protocol frames only, request size is bounded and EOF is
classified instead of hanging.

Requires the heavy-gate build output; run ``just build-daemon`` first.
"""
import json
import select
import socket
import subprocess

from harness import DAEMON, ROOT, fake_real_transport_env, free_port, require_binary


def wait_readable(stream, timeout=3.0):
    ready, _, _ = select.select([stream], [], [], timeout)
    if not ready:
        raise TimeoutError("daemon stdio response timeout")


def main():
    require_binary(DAEMON)
    with fake_real_transport_env() as (env, marker):
        port = free_port()
        proc = subprocess.Popen(
            [str(DAEMON), f"127.0.0.1:{port}", "--stdio"],
            cwd=ROOT,
            env=env,
            stdin=subprocess.PIPE,
            stdout=subprocess.PIPE,
            stderr=subprocess.PIPE,
            text=True,
            bufsize=1,
        )
        try:
            wait_readable(proc.stderr)
            banner = proc.stderr.readline()
            assert "mock-only" in banner, banner
            assert f"tcp=127.0.0.1:{port}" not in banner, banner

            try:
                socket.create_connection(("127.0.0.1", port), timeout=0.2).close()
            except OSError:
                pass
            else:
                raise AssertionError("--stdio bound the requested TCP address")

            proc.stdin.write('{"op":"list_devices"}\n')
            proc.stdin.flush()
            wait_readable(proc.stdout)
            line = proc.stdout.readline()
            response = json.loads(line)
            assert response["ok"] and response["data"]["devices"][0]["id"] == "local"
            assert line == json.dumps(response, separators=(",", ":")) + "\n", line

            proc.stdin.write("x" * 70_000 + "\n")
            proc.stdin.flush()
            wait_readable(proc.stdout)
            oversized = json.loads(proc.stdout.readline())
            assert oversized == {"ok": False, "data": {"error": {"code": "request_too_large"}}}
            assert proc.wait(timeout=3) == 0
            assert proc.stdout.read() == "", "stdout contained non-protocol output"
            assert not marker.exists(), "stdio mock mode invoked adb/scrcpy"
        finally:
            if proc.poll() is None:
                proc.kill()
            proc.communicate(timeout=3)

        partial = subprocess.run(
            [str(DAEMON), "--stdio"],
            cwd=ROOT,
            env=env,
            input='{"op":',
            text=True,
            capture_output=True,
            timeout=3,
        )
        assert partial.returncode == 0, partial.stderr
        assert json.loads(partial.stdout) == {
            "ok": False,
            "data": {"error": {"code": "invalid_request"}},
        }
        assert partial.stdout.count("\n") == 1
        assert "mock-only" in partial.stderr
        assert not marker.exists(), "stdio EOF mock mode invoked adb/scrcpy"
    print("stdio contract: no TCP bind, bounded reads, EOF classification and protocol-only stdout passed")


if __name__ == "__main__":
    main()
