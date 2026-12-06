#!/usr/bin/env python3
"""Safe loopback-only mock smoke test. Never talks to ADB or real devices."""
from harness import Daemon, acquire, error_code, execute


def main():
    with Daemon() as daemon:
        devices = daemon.rpc({"op": "list_devices"})
        assert devices["ok"], devices
        device = devices["data"]["devices"][0]
        assert device["id"] == "local"
        assert device["backend"]["mock"] is True
        assert device["backend"]["real_device"] is False
        assert device["backend"]["real_transport_calls"] == 0

        lease = acquire(daemon, actor="smoke")
        action = execute(
            daemon,
            lease,
            {"action": "tap", "params": {"x": 10, "y": 20}},
        )
        assert action["ok"] and "executed" in action["data"], action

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
        assert after_late["data"]["backend"]["action_calls"] == before_late["data"]["backend"]["action_calls"]
        assert after_late["data"]["backend"]["last_action"] == before_late["data"]["backend"]["last_action"]
    print("integration smoke: loopback, mock backend, lease, takeover and late-action rejection passed")


if __name__ == "__main__":
    main()
