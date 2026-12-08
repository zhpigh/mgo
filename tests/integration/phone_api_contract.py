#!/usr/bin/env python3
"""Prove the daemon phone API listener serves the eight closed routes.

This contract is deterministic and device-free. It launches the real
``mgo-daemon --backend phone`` binary on a free loopback port and drives it over
a real socket, so a route is proven *served*, not merely compiled:

* all eight closed phone routes return the daemon's own authority outcome or a
  daemon authority refusal, never a transport failure;
* the closed DTO is enforced on the wire: an unknown field, a wrong
  ``api_version`` and an oversized body are all rejected, and a rejected
  surface creates no claim (the same session/claim then opens successfully);
* a non-loopback ``--phone-api`` bind is refused at startup;
* the MCP ``--phase1`` surface reaches the live daemon for every one of the
  eight ``mgo_phase1_*`` phone tools (none reports ``backend_disconnected``),
  while the five WP1 tools fail closed with ``unsupported_capability`` and the
  specific "no WP1 endpoint is served" reason.

No real device, ADB, credential, account, message body, or network service is
used. The daemon's effect path is the compiled ``AndroidInputAdapter`` over the
in-process mock transport.
"""
import sys

sys.dont_write_bytecode = True

import contextlib
import json
import os
import subprocess
import time

from harness import DAEMON, MCP, ROOT, free_port, require_binary, rpc, wait_tcp

DEVICE = "android-mock-1"
MAX_REQUEST_BYTES = 65_536
UUID_ONE = "11111111-1111-1111-1111-111111111111"
UUID_TWO = "22222222-2222-2222-2222-222222222222"


def epoch_ms() -> int:
    return int(time.time() * 1000)


def authority_scope() -> dict:
    return {
        "target_lineage_id": "phone-lineage-1",
        "target_id": "phone-target-1",
        "target_kind": "connected_phone",
        "deployment_mode": "desktop_installation",
        "control_direction": "connected_phone",
        "device_id": DEVICE,
        "app_id": None,
        "surface_id": None,
        "origin_peer_id": None,
        "pairing_id": None,
        "remote_principal_id": None,
        "remote_session_generation": None,
    }


def claim_request(session_id: str = "session-1", claim_id: str = "claim-1") -> dict:
    return {
        "api_version": "2",
        "op": "claim_open",
        "request": {
            "device_id": DEVICE,
            "session_id": session_id,
            "claim_id": claim_id,
            "actor_id": "actor-1",
            "daemon_instance_id": "daemon-1",
            "os_user_id": "os-user-1",
            "os_session_id": "login-1",
            "transport_generation": 1,
            "fence_epoch": 1,
            "session_generation": 1,
            "capability_revision": 1,
            "backend_exclusivity": {
                "evidence_id": "evidence-1",
                "kind": "mock_contract",
                "source": "phone-api-contract",
                "source_version": "1",
                "observed_at_ms": 1,
                "hash": "0" * 64,
                "interpretation": "deterministic hosted-lane evidence",
            },
        },
    }


def submit_ai_request(session: dict) -> dict:
    now = epoch_ms()
    return {
        "api_version": "2",
        "op": "submit_ai",
        "request": {
            "operation_id": UUID_ONE,
            "device_id": DEVICE,
            "authority_scope": authority_scope(),
            "target_id": "phone-target-1",
            "surface_id": None,
            "session_id": session["session_id"],
            "claim_id": session["claim_id"],
            "claim_epoch": session["claim_epoch"],
            "fence_epoch": session["fence_epoch"],
            "actor": {
                "actor_class": "ai_or_untrusted_same_user",
                "actor_id": "actor-1",
                "harness": None,
            },
            "action": {"action": "tap", "params": {"x": 3, "y": 4}},
            "preconditions": [{"predicate": {"predicate": "target_available"}}],
            "wait_predicate": None,
            "postconditions": [{"predicate": {"predicate": "target_available"}}],
            "held_inputs": [],
            "deadline": {"clock_id": session["daemon_boot_id"], "millis": now + 6000},
            "timeout_ms": 10000,
            "idempotency_key": "idempotency-1",
            "request_id": "request-1",
            "correlation_id": "correlation-1",
            "cancellation_token": None,
        },
    }


def takeover_request(session: dict) -> dict:
    now = epoch_ms()
    return {
        "api_version": "2",
        "op": "human_takeover",
        "request": {
            "actor": {
                "actor_class": "ai_or_untrusted_same_user",
                "actor_id": "actor-1",
                "harness": None,
            },
            "credential": {
                "credential_id": "credential-1",
                "issuer": "synthetic-hosted-lane",
                "subject_actor_id": "human-1",
                "nonce": "nonce-000000000001",
                "device_id": DEVICE,
                "session_id": session["session_id"],
                "claim_id": session["claim_id"],
                "claim_epoch": session["claim_epoch"],
                "os_user_id": "os-user-1",
                "os_session_id": "login-1",
                "issued_at_ms": now - 1000,
                "expires_at_ms": now + 1000,
                "scope": {"allowed_actions": ["tap"]},
                "proof": {
                    "kind": "os_attestation",
                    "method": "mock",
                    "attestation": "synthetic-proof",
                },
            },
        },
    }


def submit_human_request(session: dict) -> dict:
    return {
        "api_version": "2",
        "op": "submit_human",
        "request": {
            "operation_id": UUID_TWO,
            "idempotency_key": "idempotency-human",
            "grant_id": "grant-unknown-1",
            "device_id": DEVICE,
            "session_id": session["session_id"],
            "claim_id": session["claim_id"],
            "claim_epoch": session["claim_epoch"],
            "expected_fence_epoch": session["fence_epoch"],
            "action": {"action": "tap", "params": {"x": 5, "y": 6}},
        },
    }


def release_request() -> dict:
    return {
        "api_version": "2",
        "op": "release_human_grant",
        "request": {"grant_id": "grant-unknown-1"},
    }


def fence_request(session: dict) -> dict:
    return {
        "api_version": "2",
        "op": "emergency_fence",
        "request": {
            "actor": {
                "actor_class": "ai_or_untrusted_same_user",
                "actor_id": "actor-1",
                "harness": None,
            },
            "device_id": DEVICE,
            "session_id": session["session_id"],
            "claim_id": session["claim_id"],
            "claim_epoch": session["claim_epoch"],
        },
    }


class PhoneDaemon:
    """A real ``--backend phone`` daemon on a free loopback port."""

    def __init__(self) -> None:
        require_binary(DAEMON)
        self.port = free_port()
        self.proc = subprocess.Popen(
            [
                str(DAEMON),
                "--backend",
                "phone",
                "--phone-api",
                f"127.0.0.1:{self.port}",
            ],
            cwd=ROOT,
            stdout=subprocess.DEVNULL,
            stderr=subprocess.PIPE,
        )
        wait_tcp(self.port, self.proc)

    def rpc(self, request: dict) -> dict:
        return rpc(self.port, request)

    def stop(self) -> str:
        if self.proc.poll() is None:
            self.proc.terminate()
        try:
            _, stderr = self.proc.communicate(timeout=3)
        except subprocess.TimeoutExpired:
            self.proc.kill()
            _, stderr = self.proc.communicate(timeout=3)
        return stderr.decode()

    def __enter__(self):
        return self

    def __exit__(self, exc_type, exc, tb):
        self.stop()


def outcome_tag(reply: dict) -> str:
    assert "error" not in reply, reply
    return reply["outcome"]["outcome"]


def error_code(reply: dict) -> str:
    assert "outcome" not in reply, reply
    return reply["error"]["code"]


def raw_wire_contract() -> None:
    with PhoneDaemon() as daemon:
        # --- Closed DTO enforcement, before any claim exists. ---
        unknown_field = {
            "api_version": "2",
            "op": "recover",
            "request": {"unexpected": True},
        }
        assert error_code(daemon.rpc(unknown_field)) == "invalid_request"

        wrong_version = {"api_version": "3", "op": "recover", "request": {}}
        assert error_code(daemon.rpc(wrong_version)) == "invalid_request"

        oversized = "x" * (MAX_REQUEST_BYTES + 1)
        assert error_code(daemon.rpc(oversized)) == "invalid_request"

        # None of the rejected surfaces created a claim: this exact
        # session/claim pair opens successfully now.
        assert outcome_tag(daemon.rpc(claim_request())) == "claim_opened"

        # A fresh daemon for the ordered route walk (recover must run on an
        # empty runtime, equivalent to a restarted daemon).
    with PhoneDaemon() as daemon:
        assert outcome_tag(daemon.rpc({"api_version": "2", "op": "recover", "request": {}})) == (
            "recovered"
        )

        claimed = daemon.rpc(claim_request("session-route", "claim-route"))
        assert outcome_tag(claimed) == "claim_opened"
        session = claimed["outcome"]["session"]
        assert session["device_id"] == DEVICE
        assert session["daemon_boot_id"] == "phone-daemon-boot-1"

        launch = submit_ai_request(session)
        launch["request"]["action"] = {"action": "launch_app", "params": {"target": {
            "target": "connected_phone", "device_id": DEVICE, "package": "org.example.synthetic"
        }}}
        launch["api_version"] = "1"
        legacy = daemon.rpc(launch)
        assert legacy["api_version"] == "1" and error_code(legacy) == "protocol_version_mismatch"
        launch["api_version"] = "2"
        assert error_code(daemon.rpc(launch)) == "unsupported_capability"
        empty = daemon.rpc({"api_version": "1", "op": "dispatch_next", "request": {}})
        assert empty["api_version"] == "1" and empty["outcome"]["result"] is None

        admitted = daemon.rpc(submit_ai_request(session))
        assert outcome_tag(admitted) == "ai_admission"
        assert admitted["outcome"]["admission"]["admission"] == "admitted"

        dispatched = daemon.rpc({"api_version": "2", "op": "dispatch_next", "request": {}})
        assert outcome_tag(dispatched) == "dispatched"
        result = dispatched["outcome"]["result"]
        # The real Android adapter over the mock transport completed the tap.
        assert result["state"] == "completed"
        assert result["was_dispatched"] is True
        assert result["operation_id"] == UUID_ONE

        takeover = daemon.rpc(takeover_request(session))
        assert outcome_tag(takeover) == "human_takeover"
        decision = takeover["outcome"]["decision"]
        # The route is served; there is no human credential provider in Phase 1,
        # so the daemon authority refuses the credential. No grant is created.
        assert decision["decision"] == "rejected"
        assert decision["error"] == "broker_unavailable"

        # An unknown grant proves the request reached the daemon's authority:
        # the refusal is a daemon decision, not a transport failure.
        assert error_code(daemon.rpc(submit_human_request(session))) == (
            "human_action_not_authorized"
        )
        assert error_code(daemon.rpc(release_request())) == "human_action_not_authorized"

        fenced = daemon.rpc(fence_request(session))
        assert outcome_tag(fenced) == "emergency_fence"
        assert fenced["outcome"]["decision"]["decision"] == "fenced"
        assert fenced["outcome"]["decision"]["journaled"] is True


def non_loopback_is_refused() -> None:
    require_binary(DAEMON)
    port = free_port()
    completed = subprocess.run(
        [str(DAEMON), "--backend", "phone", "--phone-api", f"0.0.0.0:{port}"],
        cwd=ROOT,
        capture_output=True,
        text=True,
        timeout=10,
    )
    assert completed.returncode == 2, (completed.returncode, completed.stderr)
    assert "loopback" in completed.stderr, completed.stderr


class McpPhase1:
    """Minimal JSON-RPC stdio client for the real ``mgo-mcp --phase1`` server."""

    def __init__(self, addr: str) -> None:
        require_binary(MCP)
        env = os.environ.copy()
        env["MGO_PHONE_API_ADDR"] = addr
        env["PYTHONDONTWRITEBYTECODE"] = "1"
        self.proc = subprocess.Popen(
            [str(MCP), "--phase1"],
            cwd=ROOT,
            env=env,
            stdin=subprocess.PIPE,
            stdout=subprocess.PIPE,
            stderr=subprocess.PIPE,
        )
        self._request({"jsonrpc": "2.0", "id": 1, "method": "initialize"})
        self._send({"jsonrpc": "2.0", "method": "notifications/initialized"})

    def _send(self, message: dict) -> None:
        assert self.proc.stdin is not None
        self.proc.stdin.write((json.dumps(message) + "\n").encode())
        self.proc.stdin.flush()

    def _read(self) -> dict:
        assert self.proc.stdout is not None
        line = self.proc.stdout.readline()
        assert line, "mgo-mcp closed without a response"
        return json.loads(line)

    def _request(self, message: dict) -> dict:
        self._send(message)
        return self._read()

    def call(self, name: str, arguments: dict) -> dict:
        response = self._request(
            {
                "jsonrpc": "2.0",
                "id": 2,
                "method": "tools/call",
                "params": {"name": name, "arguments": arguments},
            }
        )
        assert "result" in response, response
        text = response["result"]["content"][0]["text"]
        return json.loads(text)

    def stop(self) -> None:
        if self.proc.poll() is None:
            self.proc.terminate()
        try:
            self.proc.communicate(timeout=3)
        except subprocess.TimeoutExpired:
            self.proc.kill()
            self.proc.communicate(timeout=3)

    def __enter__(self):
        return self

    def __exit__(self, exc_type, exc, tb):
        self.stop()


def mcp_reaches_the_daemon() -> None:
    with PhoneDaemon() as daemon, McpPhase1(f"127.0.0.1:{daemon.port}") as mcp:
        def phone_args(request: dict) -> dict:
            arguments = {"api_version": request["api_version"]}
            arguments.update(request["request"])
            return arguments

        # The eight phone tools must reach the live daemon. A transport failure
        # would report delivery "not_sent" / code "backend_disconnected".
        def reached(name: str, request: dict) -> dict:
            result = mcp.call(name, phone_args(request))
            code = (result.get("error") or {}).get("code")
            assert code != "backend_disconnected", (name, result)
            assert result["delivery"] != "not_sent", (name, result)
            return result

        recovered = reached("mgo_phase1_recover", {"api_version": "2", "request": {}})
        assert recovered["outcome"]["outcome"] == "recovered"

        claimed = reached("mgo_phase1_claim_open", claim_request("session-mcp", "claim-mcp"))
        assert claimed["outcome"]["outcome"] == "claim_opened"
        session = claimed["outcome"]["session"]

        admitted = reached("mgo_phase1_submit_ai", submit_ai_request(session))
        assert admitted["outcome"]["outcome"] == "ai_admission"

        dispatched = reached("mgo_phase1_dispatch_next", {"api_version": "2", "request": {}})
        assert dispatched["outcome"]["outcome"] == "dispatched"

        takeover = reached("mgo_phase1_human_takeover", takeover_request(session))
        assert takeover["outcome"]["outcome"] == "human_takeover"

        refused = reached("mgo_phase1_submit_human", submit_human_request(session))
        assert refused["error"]["code"] == "human_action_not_authorized"

        refused = reached("mgo_phase1_release_human_grant", release_request())
        assert refused["error"]["code"] == "human_action_not_authorized"

        fenced = reached("mgo_phase1_emergency_fence", fence_request(session))
        assert fenced["outcome"]["outcome"] == "emergency_fence"

        # The five WP1 tools have no endpoint and must say so specifically.
        wp1_arguments = {
            "mgo_phase1_negotiate": {"version": {"major": 1, "minor": 0}},
            "mgo_phase1_discover": {"version": {"major": 1, "minor": 0}},
            "mgo_phase1_session": {
                "version": {"major": 1, "minor": 0},
                "device_id": DEVICE,
            },
            "mgo_phase1_observe_ui_tree": {"version": {"major": 1, "minor": 0}},
            "mgo_phase1_audit_summary": {"version": {"major": 1, "minor": 0}},
        }
        for name, arguments in wp1_arguments.items():
            result = mcp.call(name, arguments)
            assert result["error"]["code"] == "unsupported_capability", (name, result)
            detail = result["error"]["detail"]
            assert "no WP1 endpoint is served" in detail, (name, detail)

        capabilities = mcp.call("mgo_phase1_capabilities", {})
        assert len(capabilities["outcome"]["tools"]) == 14
        transport = capabilities["outcome"]["transport"]
        assert transport["listener_shipped"] is True
        assert transport["wp1_endpoint_served"] is False


def main() -> None:
    raw_wire_contract()
    non_loopback_is_refused()
    mcp_reaches_the_daemon()
    print(
        "phone API listener contract: eight closed routes served over a real "
        "loopback socket; unknown field, wrong api_version and oversized body "
        "rejected with no authority created; non-loopback bind refused; eight "
        "MCP phone tools reach the live daemon; five WP1 tools report "
        "'no WP1 endpoint is served'"
    )


if __name__ == "__main__":
    main()
