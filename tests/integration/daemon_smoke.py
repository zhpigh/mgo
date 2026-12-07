#!/usr/bin/env python3
"""Safe loopback-only mock smoke test. Never talks to ADB or real devices.

Ported from the Phase 0 gate (commit 14e8aa515576ec56b869f790c0e5b23d538f0f1f).
The Phase 1 daemon keeps the same mock contract surface: a loopback TCP
transport, the mock Android backend and the legacy protocol that the CLI and
the MCP server speak. The Phase 1 additions (phone API bridge, shared desktop
authority runtime) are covered by ``mock_contract.py``.

Requires the heavy-gate build output; run ``just build-daemon`` first.
"""
from harness import Daemon, acquire, error_code, execute, fake_real_transport_env


def main():
    with fake_real_transport_env() as (env, marker):
        with Daemon(env=env) as daemon:
            devices = daemon.rpc({"op": "list_devices"})
            assert devices["ok"], devices
            device = devices["data"]["devices"][0]
            assert device["id"] == "local"
            assert device["backend"]["mock"] is True
            assert device["backend"]["real_device"] is False
            assert device["backend"]["real_transport_calls"] == 0
            assert device["backend"]["transport"] == "mock-contract", device
            assert device["capabilities"], device

            lease = acquire(daemon, actor="smoke")
            action = execute(
                daemon,
                lease,
                {"action": "tap", "params": {"x": 10, "y": 20}},
            )
            assert action["ok"] and "executed" in action["data"], action
            after_action = daemon.rpc({"op": "get_backend", "device_id": "local"})
            backend = after_action["data"]["backend"]
            assert backend["action_calls"] == 1, backend
            assert backend["action_attempts"] == 1, backend
            assert backend["input_reached_device"] is False, backend

            takeover = daemon.rpc({"op": "take_over", "device_id": "local"})
            assert takeover["ok"] and takeover["data"]["owner"] == "human"
            before_late = daemon.rpc({"op": "get_backend", "device_id": "local"})
            assert before_late["ok"], before_late
            late = execute(
                daemon,
                lease,
                {"action": "tap", "params": {"x": 10, "y": 20}},
            )
            assert error_code(late) == "invalid_lease", late
            after_late = daemon.rpc({"op": "get_backend", "device_id": "local"})
            assert after_late["ok"], after_late
            for field in ("action_calls", "action_attempts", "last_action"):
                assert after_late["data"]["backend"][field] == before_late["data"]["backend"][field], field
        assert not marker.exists(), "mock daemon invoked adb/scrcpy"
    print(
        "integration smoke: loopback, mock backend, lease, takeover and late-action rejection passed"
    )


if __name__ == "__main__":
    main()
