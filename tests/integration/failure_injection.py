#!/usr/bin/env python3
"""Deterministic transport, failure-injection and restart regressions.

Ported from the Phase 0 gate (commit 14e8aa515576ec56b869f790c0e5b23d538f0f1f).
The Phase 1 daemon keeps the same mock failure modes and the same transport
classification: malformed input, oversized input, read timeout, EOF, lease
expiry, mock backend failure, reconnect and restart fencing.

Requires the heavy-gate build output; run ``just build-daemon`` first.
"""
import socket
import time

from harness import Daemon, acquire, error_code, execute, fake_real_transport_env


def connect(port):
    return socket.create_connection(("127.0.0.1", port), timeout=2)


def read_line(sock):
    data = b""
    while not data.endswith(b"\n"):
        chunk = sock.recv(4096)
        if not chunk:
            break
        data += chunk
    return data


def transport_cases(daemon):
    with connect(daemon.port) as sock:
        sock.sendall(b"{\n")
        assert b"invalid_request" in read_line(sock)

    with connect(daemon.port) as sock:
        sock.sendall(b"\xff\n")
        assert b"invalid_request" in read_line(sock)

    with connect(daemon.port) as sock:
        sock.sendall(b"x" * 70_000 + b"\n")
        sock.shutdown(socket.SHUT_WR)
        data = b""
        while True:
            chunk = sock.recv(4096)
            if not chunk:
                break
            data += chunk
        assert data.count(b"\n") == 1, data
        assert b"request_too_large" in data

    with connect(daemon.port) as sock:
        sock.sendall(b'{"op":')
        sock.shutdown(socket.SHUT_WR)
        assert b"invalid_request" in read_line(sock)
        assert sock.recv(1) == b"", "partial EOF did not close the connection"

    with connect(daemon.port) as sock:
        assert b"request_timeout" in read_line(sock)
        assert sock.recv(1) == b"", "read timeout did not close the connection"

    assert daemon.rpc({"op": "get_status", "device_id": "local"})["ok"]


def failure_case(failure, expected, env):
    with Daemon(extra_args=["--mock-failure", failure], env=env) as daemon:
        lease = acquire(daemon)
        response = execute(
            daemon,
            lease,
            {"action": "tap", "params": {"x": 1, "y": 2}},
            timeout_ms=20,
        )
        assert error_code(response) == expected, response
        if failure == "disconnect":
            status = daemon.rpc({"op": "get_status", "device_id": "local"})
            assert status["data"]["online"] is False
            assert error_code(daemon.rpc({
                "op": "acquire_lease",
                "device_id": "local",
                "ttl_ms": 1000,
                "actor_id": "offline",
            })) == "backend_disconnected"
            reconnected = daemon.rpc({"op": "reconnect", "device_id": "local"})
            assert reconnected["ok"] and reconnected["data"]["online"] is True
            assert error_code(execute(
                daemon,
                lease,
                {"action": "tap", "params": {"x": 1, "y": 2}},
                timeout_ms=20,
            )) == "invalid_lease"
            acquire(daemon, actor="after-reconnect")


def main():
    with fake_real_transport_env() as (env, marker):
        with Daemon(extra_args=["--read-timeout-ms", "50"], env=env) as daemon:
            closed_port = daemon.port
            transport_cases(daemon)
            expired = acquire(daemon, ttl_ms=50)
            time.sleep(0.08)
            assert error_code(execute(
                daemon,
                expired,
                {"action": "tap", "params": {"x": 0, "y": 0}},
            )) == "invalid_lease"
        try:
            socket.create_connection(("127.0.0.1", closed_port), timeout=0.2).close()
        except OSError:
            pass
        else:
            raise AssertionError("daemon termination left the TCP listener open")
        assert not marker.exists()

        failure_case("timeout", "backend_timeout", env)
        failure_case("disconnect", "backend_disconnected", env)
        failure_case("error", "backend_error", env)

        with Daemon(extra_args=["--mock-delay-ms", "100"], env=env) as daemon:
            lease = acquire(daemon)
            assert error_code(execute(
                daemon,
                lease,
                {"action": "tap", "params": {"x": 0, "y": 0}},
                timeout_ms=10,
            )) == "backend_timeout"

        old_daemon = Daemon(env=env)
        try:
            old_lease = acquire(old_daemon, actor="before-restart")
        finally:
            old_daemon.stop()
        with Daemon(env=env) as new_daemon:
            new_lease = acquire(new_daemon, actor="after-restart")
            assert old_lease["session_id"] != new_lease["session_id"]
            assert old_lease["lease_id"] == new_lease["lease_id"]
            assert old_lease["fence"] == new_lease["fence"]
            assert error_code(execute(
                new_daemon,
                old_lease,
                {"action": "tap", "params": {"x": 9, "y": 9}},
            )) == "invalid_lease"
            assert execute(
                new_daemon,
                new_lease,
                {"action": "tap", "params": {"x": 9, "y": 9}},
            )["ok"]
        assert not marker.exists(), "failure-injection scenarios invoked adb/scrcpy"
    print("failure injection: EOF/timeouts, malformed input, expiry, disconnect/reconnect and restart passed")


if __name__ == "__main__":
    main()
