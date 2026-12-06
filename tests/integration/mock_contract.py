#!/usr/bin/env python3
"""Browser/HTTP and Android mock-boundary contract tests."""
import json
import urllib.error

from harness import Daemon, acquire, error_code, execute, fake_real_transport_env


def main():
    with fake_real_transport_env() as (env, marker):
        daemon = Daemon(http=True, env=env)
        try:
            page = daemon.http("/")
            assert "Mock backend" in page
            assert "not a real device" in page
            assert "Human override" in page
            assert "No frame." in page

            status = daemon.http("/api/status")
            assert status["ok"]
            assert status["data"]["owner"] == "idle"
            assert status["data"]["backend"]["transport"] == "mock-contract"
            assert status["data"]["backend"]["real_transport_calls"] == 0

            backend = daemon.http("/api/backend")
            assert backend["data"]["backend"]["mock"] is True
            assert "mock_observation" in backend["data"]["capabilities"]
            assert "screen_stream" not in backend["data"]["capabilities"]

            lease = acquire(daemon, actor="browser-contract")
            ai = daemon.http(
                "/api/rpc",
                body={
                    "op": "execute",
                    "device_id": "local",
                    "lease_id": lease["lease_id"],
                    "fence": lease["fence"],
                    "session_id": lease["session_id"],
                    "action": {"action": "tap", "params": {"x": 11, "y": 22}},
                    "timeout_ms": 1000,
                },
            )
            assert ai["ok"], ai
            assert daemon.http("/api/status")["data"]["owner"] == "ai"

            takeover = daemon.http(
                "/api/rpc", body={"op": "take_over", "device_id": "local"}
            )
            assert takeover["data"]["owner"] == "human"
            late = execute(
                daemon,
                lease,
                {"action": "tap", "params": {"x": 11, "y": 22}},
            )
            assert error_code(late) == "invalid_lease"

            human = daemon.http(
                "/api/rpc",
                body={
                    "op": "human_input",
                    "device_id": "local",
                    "action": {"action": "tap", "params": {"x": 33, "y": 44}},
                    "timeout_ms": 1000,
                },
            )
            assert human["ok"] and human["data"]["owner"] == "human", human
            assert daemon.http("/api/status")["data"]["backend"]["last_action"] == "tap"

            secret = "synthetic-secret-123"
            human_text = daemon.http(
                "/api/rpc",
                body={
                    "op": "human_input",
                    "device_id": "local",
                    "action": {"action": "input_text", "params": {"text": secret}},
                    "timeout_ms": 1000,
                },
            )
            assert human_text["ok"], human_text
            assert secret not in json.dumps(human_text)
            observed = daemon.http("/api/status")
            assert observed["data"]["backend"]["last_action"] == "input_text"
            assert secret not in json.dumps(observed)

            paused = daemon.http(
                "/api/rpc", body={"op": "pause", "device_id": "local"}
            )
            assert paused["data"]["paused"] is True
            blocked = daemon.rpc(
                {
                    "op": "acquire_lease",
                    "device_id": "local",
                    "ttl_ms": 1000,
                    "actor_id": "paused-test",
                }
            )
            assert error_code(blocked) == "paused"
            resumed = daemon.http(
                "/api/rpc", body={"op": "resume", "device_id": "local"}
            )
            assert resumed["data"]["paused"] is False

            try:
                daemon.http(
                    "/api/rpc",
                    body=b'{"op":',
                    method="POST",
                )
            except urllib.error.HTTPError as error:
                assert error.code == 400
            else:
                raise AssertionError("malformed HTTP JSON was accepted")

            assert not marker.exists(), "mock mode invoked adb/scrcpy"
        finally:
            stderr = daemon.stop()
        assert secret not in stderr
        assert "[redacted]" in stderr
        assert not marker.exists(), "mock mode invoked adb/scrcpy"
    print("mock contract: browser mirror, human fencing, privacy and no-real-transport proof passed")


if __name__ == "__main__":
    main()
