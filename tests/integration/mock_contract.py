#!/usr/bin/env python3
"""Browser/HTTP and Android mock-boundary contract tests."""
import concurrent.futures
import http.client
import json
import threading
import urllib.error

from harness import Daemon, acquire, error_code, execute, fake_real_transport_env


def raw_http(port, method, path, *, body=None, headers=None):
    connection = http.client.HTTPConnection("127.0.0.1", port, timeout=4)
    try:
        connection.request(method, path, body=body, headers=headers or {})
        response = connection.getresponse()
        return response.status, response.read()
    finally:
        connection.close()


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

            max_lease = acquire(daemon, ttl_ms=300000, actor="ttl-max")
            assert max_lease["ttl_ms"] == 300000
            released_max = daemon.rpc(
                {
                    "op": "release_lease",
                    "device_id": "local",
                    "lease_id": max_lease["lease_id"],
                    "fence": max_lease["fence"],
                    "session_id": max_lease["session_id"],
                }
            )
            assert released_max["ok"], released_max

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

            barrier = threading.Barrier(3)

            def concurrent_execute(action):
                barrier.wait()
                return daemon.rpc(
                    {
                        "op": "execute",
                        "device_id": "local",
                        "lease_id": lease["lease_id"],
                        "fence": lease["fence"],
                        "session_id": lease["session_id"],
                        "action": action,
                        "timeout_ms": 1000,
                    }
                )

            with concurrent.futures.ThreadPoolExecutor(max_workers=2) as pool:
                tap_future = pool.submit(
                    concurrent_execute,
                    {"action": "tap", "params": {"x": 101, "y": 202}},
                )
                swipe_future = pool.submit(
                    concurrent_execute,
                    {
                        "action": "swipe",
                        "params": {"x1": 11, "y1": 22, "x2": 33, "y2": 44},
                    },
                )
                barrier.wait()
                tap_response = tap_future.result(timeout=5)
                swipe_response = swipe_future.result(timeout=5)
            assert tap_response["data"]["executed"] == {
                "tap": {"x": 101, "y": 202}
            }, tap_response
            assert swipe_response["data"]["executed"] == {
                "swipe": {"x1": 11, "y1": 22, "x2": 33, "y2": 44}
            }, swipe_response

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

            status, payload = raw_http(
                daemon.http_port,
                "POST",
                "/api/rpc",
                body=b'{"op":"pause","device_id":"local"}',
                headers={"Content-Type": "text/plain", "Origin": "http://evil.example"},
            )
            assert status == 403, (status, payload)
            assert json.loads(payload)["data"]["error"]["code"] == "cross_origin_request"
            assert daemon.http("/api/status")["data"]["paused"] is False

            status, payload = raw_http(
                daemon.http_port,
                "POST",
                "/api/rpc",
                body=b'{"op":"get_status","device_id":"local"}',
                headers={"Host": "evil.example", "Content-Type": "application/json"},
            )
            assert status == 403, (status, payload)
            assert json.loads(payload)["data"]["error"]["code"] == "invalid_host"

            status, payload = raw_http(
                daemon.http_port,
                "POST",
                "/api/rpc",
                body=b'{"op":"get_status","device_id":"local"}',
                headers={"Content-Type": "text/plain"},
            )
            assert status == 415, (status, payload)
            assert json.loads(payload)["data"]["error"]["code"] == "unsupported_media_type"

            status, payload = raw_http(
                daemon.http_port,
                "POST",
                "/api/rpc",
                body=b'{"op":"get_status","device_id":"local"}',
                headers={
                    "Content-Type": "application/json",
                    "Origin": f"http://127.0.0.1:{daemon.http_port}",
                },
            )
            assert status == 200, (status, payload)
            assert json.loads(payload)["ok"] is True

            assert not marker.exists(), "mock mode invoked adb/scrcpy"
        finally:
            stderr = daemon.stop()
        assert secret not in stderr
        assert "[redacted]" in stderr
        assert not marker.exists(), "mock mode invoked adb/scrcpy"
    print("mock contract: browser mirror, human fencing, privacy and no-real-transport proof passed")


if __name__ == "__main__":
    main()
