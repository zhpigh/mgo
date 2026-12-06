#!/usr/bin/env python3
"""MCP stdio JSON-RPC contract tests against the mock daemon.

Ported from the Phase 0 gate (commit 14e8aa515576ec56b869f790c0e5b23d538f0f1f).
The Phase 1 MCP server keeps the same JSON-RPC stdio contract: the
initialization handshake gates the tool routes, the tool schemas are pinned,
tool results wrap the daemon response and carry ``isError``, and malformed or
unknown messages are answered with the JSON-RPC error codes.

Requires the heavy-gate build output; run ``just build-daemon`` first.
"""
import json
import select
import subprocess

from harness import MCP, Daemon, fake_real_transport_env, require_binary

EXPECTED_TOOL_COUNT = 12


class Mcp:
    def __init__(self, addr, env):
        env = env.copy()
        env["MGO_DAEMON_ADDR"] = addr
        self.proc = subprocess.Popen(
            [str(MCP)],
            cwd=str(MCP.parents[2]),
            env=env,
            stdin=subprocess.PIPE,
            stdout=subprocess.PIPE,
            stderr=subprocess.PIPE,
            text=True,
            bufsize=1,
        )

    def send(self, value):
        self.proc.stdin.write(json.dumps(value) + "\n")
        self.proc.stdin.flush()

    def read(self, timeout=4.0):
        ready, _, _ = select.select([self.proc.stdout], [], [], timeout)
        if not ready:
            raise TimeoutError("MCP response timeout")
        line = self.proc.stdout.readline()
        if not line:
            raise RuntimeError(self.proc.stderr.read())
        return json.loads(line)

    def call(self, id_, method, params=None):
        message = {"jsonrpc": "2.0", "id": id_, "method": method}
        if params is not None:
            message["params"] = params
        self.send(message)
        return self.read()

    def tool(self, id_, name, arguments=None):
        return self.call(id_, "tools/call", {"name": name, "arguments": arguments or {}})

    def stop(self):
        if self.proc.poll() is None:
            self.proc.terminate()
        try:
            self.proc.communicate(timeout=3)
        except subprocess.TimeoutExpired:
            self.proc.kill()
            self.proc.communicate(timeout=3)


def tool_data(response):
    assert "result" in response, response
    result = response["result"]
    return json.loads(result["content"][0]["text"]), result["isError"]


def main():
    require_binary(MCP)
    with fake_real_transport_env() as (env, marker):
        with Daemon(env=env) as daemon:
            mcp = Mcp(f"127.0.0.1:{daemon.port}", env)
            try:
                mcp.send({"jsonrpc": "2.0", "method": "notifications/initialized"})
                notification_only = mcp.call(0, "tools/list")
                assert notification_only["error"]["code"] == -32002

                initialized = mcp.call(
                    1,
                    "initialize",
                    {
                        "protocolVersion": "2024-11-05",
                        "capabilities": {},
                        "clientInfo": {"name": "contract-test", "version": "1"},
                    },
                )
                assert initialized["jsonrpc"] == "2.0"
                assert initialized["result"]["protocolVersion"] == "2024-11-05"
                assert initialized["result"]["serverInfo"]["name"] == "mgo-mock"
                before_notification = mcp.call(10, "tools/list")
                assert before_notification["error"]["code"] == -32002
                mcp.send({"jsonrpc": "2.0", "method": "notifications/initialized"})

                listed = mcp.call(2, "tools/list")
                names = {tool["name"] for tool in listed["result"]["tools"]}
                assert len(listed["result"]["tools"]) == EXPECTED_TOOL_COUNT, listed
                acquire_schema = next(
                    tool for tool in listed["result"]["tools"]
                    if tool["name"] == "mgo_acquire_lease"
                )
                assert acquire_schema["inputSchema"]["properties"]["ttl_ms"]["maximum"] == 300000
                assert {
                    "mgo_list_devices",
                    "mgo_acquire_lease",
                    "mgo_execute",
                    "mgo_human_input",
                    "mgo_take_over",
                    "mgo_pause",
                    "mgo_reconnect",
                } <= names

                devices, is_error = tool_data(mcp.tool(3, "mgo_list_devices"))
                assert not is_error and devices["ok"]
                assert devices["data"]["devices"][0]["backend"]["mock"] is True

                lease_response, is_error = tool_data(
                    mcp.tool(4, "mgo_acquire_lease", {"ttl_ms": 30000, "actor_id": "mcp-test"})
                )
                assert not is_error and lease_response["ok"], lease_response
                lease = lease_response["data"]
                arguments = {
                    "device_id": "local",
                    "lease_id": lease["lease_id"],
                    "fence": lease["fence"],
                    "session_id": lease["session_id"],
                    "action": {"action": "tap", "params": {"x": 12, "y": 34}},
                    "timeout_ms": 1000,
                }
                executed, is_error = tool_data(mcp.tool(5, "mgo_execute", arguments))
                assert not is_error and executed["ok"], executed

                probe = "mcp-synthetic-secret-123"
                text_response = mcp.tool(
                    6,
                    "mgo_execute",
                    {
                        **arguments,
                        "action": {"action": "input_text", "params": {"text": probe}},
                    },
                )
                assert probe not in json.dumps(text_response)
                text_data, is_error = tool_data(text_response)
                assert not is_error and text_data["ok"]
                assert text_data["data"]["executed"]["input_text"] == "[redacted]"

                takeover, is_error = tool_data(mcp.tool(7, "mgo_take_over"))
                assert not is_error and takeover["data"]["owner"] == "human"
                late, is_error = tool_data(mcp.tool(8, "mgo_execute", arguments))
                assert is_error and not late["ok"]
                assert late["data"]["error"]["code"] == "invalid_lease"

                mcp.proc.stdin.write("{\n")
                mcp.proc.stdin.flush()
                malformed = mcp.read()
                assert malformed["error"]["code"] == -32700
                unknown = mcp.call(9, "no/such/method")
                assert unknown["error"]["code"] == -32601
                assert not marker.exists(), "MCP/mock daemon invoked adb/scrcpy"
            finally:
                mcp.stop()
    print("mcp contract: initialize, tools/list, tools/call, fencing and JSON-RPC errors passed")


if __name__ == "__main__":
    main()
