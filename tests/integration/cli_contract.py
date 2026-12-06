#!/usr/bin/env python3
"""CLI contract tests: every command must use the running daemon."""
import json
import subprocess
import time

from harness import CLI, Daemon, acquire, fake_real_transport_env, free_port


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


def main():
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

            human = run_cli(addr, "human-tap", "30", "40", env=env)
            assert human.returncode == 0, human.stderr
            assert json.loads(human.stdout)["data"]["owner"] == "human"

            released = run_cli(addr, "release-human", env=env)
            assert released.returncode == 0
            lease = acquire(daemon, actor="cli-text")
            secret = "cli-synthetic-secret-123"
            text = run_cli(
                addr,
                "input-text",
                str(lease["lease_id"]),
                str(lease["fence"]),
                str(lease["session_id"]),
                stdin=secret + "\n",
                env=env,
            )
            assert text.returncode == 0, text.stderr
            assert secret not in text.stdout + text.stderr
            assert "[redacted]" in text.stdout

            status = run_cli(addr, "status", env=env)
            assert status.returncode == 0
            assert json.loads(status.stdout)["data"]["owner"] == "ai"
            before_release = daemon.rpc({"op": "get_backend", "device_id": "local"})
            calls_before_release = before_release["data"]["backend"]["action_calls"]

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
            after_release = daemon.rpc({"op": "get_backend", "device_id": "local"})
            assert after_release["data"]["backend"]["action_calls"] == calls_before_release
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

        missing = run_cli(f"127.0.0.1:{free_port()}", "list-devices", env=env)
        assert missing.returncode == 3
        assert json.loads(missing.stdout)["data"]["error"]["code"] == "daemon_transport"
    print("cli contract: daemon-backed commands, session fencing, stdin privacy and transport errors passed")


if __name__ == "__main__":
    main()
