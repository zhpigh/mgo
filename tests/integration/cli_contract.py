#!/usr/bin/env python3
"""CLI contract tests: every command must use the running daemon.

Ported from the Phase 0 gate (commit 14e8aa515576ec56b869f790c0e5b23d538f0f1f).
The Phase 1 CLI keeps the same command surface and the same daemon-backed
contract: no command acts on the host, coordinates are mock-device
coordinates, stdin text is never echoed, session fencing is enforced, and a
missing daemon is reported as a transport error.

Requires the heavy-gate build output; run ``just build-daemon`` first.
"""
import json
import subprocess
import time
from concurrent.futures import ThreadPoolExecutor

from harness import CLI, Daemon, acquire, fake_real_transport_env, free_port, require_binary


def run_cli(addr, *args, stdin=None, env=None, timeout=5):
    return subprocess.run(
        [str(CLI), "--addr", addr, *args],
        cwd=str(CLI.parents[2]),
        input=stdin,
        text=True,
        capture_output=True,
        env=env,
        timeout=timeout,
    )


def tap_args(addr, lease, x, y, timeout_ms):
    return (
        addr,
        "tap",
        str(lease["lease_id"]),
        str(lease["fence"]),
        str(lease["session_id"]),
        str(x),
        str(y),
        str(timeout_ms),
    )


def backend_status(daemon):
    response = daemon.rpc({"op": "get_backend", "device_id": "local"})
    assert response["ok"], response
    return response["data"]["backend"]


def action_calls(daemon):
    """Successfully executed actions, not attempts or transport calls."""
    return backend_status(daemon)["action_calls"]


def action_attempts(daemon):
    """Every dispatched execute(), including in-flight, refused and timed-out ones."""
    return backend_status(daemon)["action_attempts"]


def wait_for_action_attempts(daemon, expected, timeout=2):
    """Wait until an action has reached the backend, executed or not."""
    deadline = time.monotonic() + timeout
    while time.monotonic() < deadline:
        attempts = action_attempts(daemon)
        if attempts >= expected:
            return attempts
        time.sleep(0.01)
    raise AssertionError(f"backend action attempts did not reach {expected}: {attempts}")


def main():
    require_binary(CLI)
    with fake_real_transport_env() as (env, marker):
        with Daemon(env=env) as daemon:
            addr = f"127.0.0.1:{daemon.port}"
            listed = run_cli(addr, "list-devices", env=env)
            assert listed.returncode == 0, listed.stderr
            assert json.loads(listed.stdout)["data"]["devices"][0]["backend"]["mock"] is True

            first = run_cli(addr, "acquire", "30000", "cli-first", env=env)
            assert first.returncode == 0, first.stderr
            first_lease = json.loads(first.stdout)["data"]
            released_first = run_cli(
                addr,
                "release",
                str(first_lease["lease_id"]),
                str(first_lease["fence"]),
                str(first_lease["session_id"]),
                env=env,
            )
            assert released_first.returncode == 0, released_first.stderr
            assert json.loads(released_first.stdout)["data"]["owner"] == "idle"

            acquired = run_cli(addr, "acquire", "30000", "cli-contract", env=env)
            assert acquired.returncode == 0, acquired.stderr
            lease = json.loads(acquired.stdout)["data"]
            assert lease["session_id"] > 0
            assert lease["lease_id"] != lease["fence"], lease

            tapped = run_cli(
                addr,
                "tap",
                str(lease["lease_id"]),
                str(lease["fence"]),
                str(lease["session_id"]),
                "10",
                "20",
                env=env,
            )
            assert tapped.returncode == 0, tapped.stderr
            assert json.loads(tapped.stdout)["ok"] is True

            takeover = run_cli(addr, "takeover", env=env)
            assert takeover.returncode == 0
            assert json.loads(takeover.stdout)["data"]["owner"] == "human"
            before_late = backend_status(daemon)

            late = run_cli(
                addr,
                "tap",
                str(lease["lease_id"]),
                str(lease["fence"]),
                str(lease["session_id"]),
                "10",
                "20",
                env=env,
            )
            assert late.returncode == 1
            assert json.loads(late.stdout)["data"]["error"]["code"] == "invalid_lease"
            after_late = backend_status(daemon)
            assert after_late["action_calls"] == before_late["action_calls"]
            assert after_late["action_attempts"] == before_late["action_attempts"]

            human = run_cli(addr, "human-tap", "30", "40", env=env)
            assert human.returncode == 0, human.stderr
            assert json.loads(human.stdout)["data"]["owner"] == "human"

            released = run_cli(addr, "release-human", env=env)
            assert released.returncode == 0
            lease = acquire(daemon, actor="cli-text")
            probe = "cli-synthetic-secret-123"
            text = run_cli(
                addr,
                "input-text",
                str(lease["lease_id"]),
                str(lease["fence"]),
                str(lease["session_id"]),
                stdin=probe + "\n",
                env=env,
            )
            assert text.returncode == 0, text.stderr
            assert probe not in text.stdout + text.stderr
            assert "[redacted]" in text.stdout

            status = run_cli(addr, "status", env=env)
            assert status.returncode == 0
            assert json.loads(status.stdout)["data"]["owner"] == "ai"
            before_release = backend_status(daemon)

            wrong_release = run_cli(
                addr,
                "release",
                str(lease["lease_id"]),
                str(lease["lease_id"]),
                str(lease["session_id"]),
                env=env,
            )
            assert wrong_release.returncode == 1, wrong_release.stdout
            assert json.loads(wrong_release.stdout)["data"]["error"]["code"] == "invalid_lease"
            still_owned = run_cli(addr, "status", env=env)
            assert still_owned.returncode == 0
            assert json.loads(still_owned.stdout)["data"]["owner"] == "ai"

            released = run_cli(
                addr,
                "release",
                str(lease["lease_id"]),
                str(lease["fence"]),
                str(lease["session_id"]),
                env=env,
            )
            assert released.returncode == 0, released.stderr
            assert json.loads(released.stdout)["data"]["owner"] == "idle"

            stale = run_cli(
                addr,
                "tap",
                str(lease["lease_id"]),
                str(lease["fence"]),
                str(lease["session_id"]),
                "70",
                "80",
                env=env,
            )
            assert stale.returncode == 1
            assert json.loads(stale.stdout)["data"]["error"]["code"] == "invalid_lease"
            after_release = backend_status(daemon)
            assert after_release["action_calls"] == before_release["action_calls"]
            assert after_release["action_attempts"] == before_release["action_attempts"]
            assert not marker.exists(), "CLI/mock daemon invoked adb/scrcpy"

        with Daemon(extra_args=["--mock-delay-ms", "3500"], env=env) as delayed:
            delayed_addr = f"127.0.0.1:{delayed.port}"
            delayed_lease = acquire(delayed, actor="cli-timeout")
            started = time.monotonic()
            delayed_tap = run_cli(
                delayed_addr,
                "tap",
                str(delayed_lease["lease_id"]),
                str(delayed_lease["fence"]),
                str(delayed_lease["session_id"]),
                "91",
                "92",
                "10000",
                env=env,
                timeout=15,
            )
            elapsed = time.monotonic() - started
            assert delayed_tap.returncode == 0, delayed_tap.stderr
            assert json.loads(delayed_tap.stdout)["ok"] is True
            assert elapsed > 3, "regression did not exercise the old three-second transport timeout"
            assert not marker.exists(), "delayed CLI/mock daemon invoked adb/scrcpy"

        with Daemon(extra_args=["--mock-delay-ms", "9000"], env=env) as queued:
            queued_addr = f"127.0.0.1:{queued.port}"
            queued_lease = acquire(queued, actor="cli-queue-deadline")
            with ThreadPoolExecutor(max_workers=1) as pool:
                first_future = pool.submit(
                    run_cli,
                    *tap_args(queued_addr, queued_lease, 101, 102, 10000),
                    env=env,
                    timeout=14,
                )
                wait_for_action_attempts(queued, 1)
                started = time.monotonic()
                second = run_cli(
                    *tap_args(queued_addr, queued_lease, 201, 202, 1000),
                    env=env,
                    timeout=7,
                )
                elapsed = time.monotonic() - started
                first = first_future.result(timeout=10)
            assert first.returncode == 0, first.stderr
            assert second.returncode == 1, second.stderr
            second_response = json.loads(second.stdout)["data"]
            assert second_response["error"]["code"] == "action_deadline_exceeded"
            assert second_response["executed"] is False
            assert 0.8 <= elapsed < 7, "queued request outlived its defined pre-client deadline"
            assert action_calls(queued) == 1, "expired queued action executed after the response"
            assert action_attempts(queued) == 1, "only the first action should reach the backend; the expired queued action must not"
            assert queued.rpc({"op": "get_status", "device_id": "local"})["data"]["queued"] == 0
            assert not marker.exists(), "queued CLI/mock daemon invoked adb/scrcpy"

        with Daemon(extra_args=["--mock-delay-ms", "9000"], env=env) as concurrent:
            concurrent_addr = f"127.0.0.1:{concurrent.port}"
            concurrent_lease = acquire(concurrent, actor="cli-concurrent-deadline")
            with ThreadPoolExecutor(max_workers=1) as pool:
                first_future = pool.submit(
                    run_cli,
                    *tap_args(concurrent_addr, concurrent_lease, 301, 302, 10000),
                    env=env,
                    timeout=14,
                )
                wait_for_action_attempts(concurrent, 1)
                started = time.monotonic()
                second = run_cli(
                    *tap_args(concurrent_addr, concurrent_lease, 401, 402, 10000),
                    env=env,
                    timeout=14,
                )
                elapsed = time.monotonic() - started
                first = first_future.result(timeout=6)
            assert first.returncode == 0, first.stderr
            assert second.returncode == 1, second.stderr
            assert json.loads(second.stdout)["data"]["error"]["code"] == "backend_timeout"
            assert 8 <= elapsed < 14, "executor wait was not included in the action deadline"
            assert action_attempts(concurrent) == 2, "the timed-out action never reached the backend"
            assert action_calls(concurrent) == 1, "only the successful action was executed"
            time.sleep(1.2)
            assert action_attempts(concurrent) == 2, "a new attempt appeared after the timeout response"
            assert action_calls(concurrent) == 1, "action executed after the timeout response"
            assert concurrent.rpc({"op": "get_status", "device_id": "local"})["data"]["queued"] == 0
            assert not marker.exists(), "concurrent CLI/mock daemon invoked adb/scrcpy"

        missing = run_cli(f"127.0.0.1:{free_port()}", "list-devices", env=env)
        assert missing.returncode == 3
        assert json.loads(missing.stdout)["data"]["error"]["code"] == "daemon_transport"
    print("cli contract: daemon-backed commands, session fencing, stdin privacy, concurrent deadlines and transport errors passed")


if __name__ == "__main__":
    main()
