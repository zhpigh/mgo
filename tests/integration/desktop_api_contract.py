#!/usr/bin/env python3
"""Prove the daemon desktop API listener serves the twelve closed routes.

This contract is deterministic and device-free. It launches the real
``mgo-daemon --backend desktop`` binary on a free loopback port and drives it
over a real socket, so a route is proven *served*, not merely compiled:

* the desktop authority route sequence -- ``capabilities``, ``connect``,
  ``activate``, ``lease``, ``submit``, ``status``, ``release`` -- reaches the
  shared ``DesktopAuthorityRuntime`` behind the listener. The asserted evidence
  is runtime state, not just reply bytes: the epochs returned by ``connect``
  are accepted by ``activate``, the dispatched submit record carries the same
  session/claim/epoch, and a submit after ``release`` is refused as stale;
* the closed DTO is enforced on the wire: an unknown field, a phone-namespace
  ``op``, a wrong ``api_version`` and an oversized body are all rejected, and a
  rejected surface creates no authority (the same lineage then connects);
* a non-loopback ``--desktop-api`` bind is refused at startup;
* the MCP ``--desktop`` surface reaches the live daemon for every one of the
  twelve ``mgo_desktop_*`` tools, and the CLI ``mgo desktop <command>`` surface
  reaches it for every one of the twelve commands.

The ``heartbeat`` route is asserted as a working authority transition on each
of the three surfaces (raw wire, MCP and CLI). Each surface independently
asserts the same three things: a heartbeat after a NONZERO elapsed interval is
accepted; a subsequent real submit proves the renewed claim is still usable;
and a heartbeat carrying a stale claim epoch is refused, so the route is not
unconditionally accepted. Renewal slides the whole claim window, so the claim
lifetime stays ``config.claim_ttl_ms``. This is deterministic mock-backend lane
evidence only: no real desktop session was observed and no device is contacted,
so it does not prove that a real desktop session heartbeats correctly.

Documented route semantics for Phase 1: a heartbeat is accepted only after a
NONZERO elapsed interval (the old defect hid behind a zero-elapsed heartbeat);
a successful renewal leaves the claim usable for real work and keeps its
lifetime exactly ``config.claim_ttl_ms``; and a duplicate heartbeat in the same
millisecond is refused as ``invalid_request`` because the new expiry must
strictly exceed the old one, while a retry in the next millisecond succeeds.
That same-instant refusal is fail-closed and consistent with the nonzero-elapsed
requirement; idempotent same-instant retries are not a Phase 1 goal.

The snapshot lifetime ceiling is deliberately NOT relaxed to make this pass.
The wire API cannot fabricate a snapshot whose claim lifetime exceeds
``config.claim_ttl_ms`` (``connect`` caps the requested TTL at the ceiling and
the daemon owns its clock), so that boundary is asserted at the snapshot it
protects by the runtime regression
``snapshot_with_claim_lifetime_above_the_ceiling_is_still_refused``; this
contract still refuses a heartbeat against a claim that is not current.

Human takeover is asserted as the EXPECTED LANE BEHAVIOUR, not as a working
feature. Phase 1 has no desktop human credential provider, so the
``human_takeover`` route can never succeed: it returns the distinct
``human_action_not_authorized`` / ``desktop_human_takeover_not_available``
refusal rather than a generic invalid-request error. The route exists so a
harness receives a stable policy refusal instead of retrying a generic error in
a loop. This contract must not be read as evidence that desktop takeover works.

No real device, ADB, credential, account, message body, or network service is
used. The daemon's effect path is the compiled desktop mock backend over the
in-process mock transport.

If the daemon cannot start in desktop mode, cannot bind the loopback port, or
cannot load the desktop backend, this script exits non-zero with the daemon's
own stderr. There is no skip path: a listener with no proof is the defect this
contract exists to catch, so a skip must never read as a pass.
"""
import sys

sys.dont_write_bytecode = True

import json
import os
import subprocess
import time

from harness import CLI, DAEMON, MCP, ROOT, free_port, require_binary, rpc, wait_tcp

DESKTOP_API_VERSION = "1"
# Mirrors mgo_desktop_runtime::api::MAX_DESKTOP_API_REQUEST_BYTES.
MAX_REQUEST_BYTES = 65_536
ACTOR = "actor-desktop-1"
OPERATION_ONE = "00000000-0000-4000-8000-000000000101"
OPERATION_TWO = "00000000-0000-4000-8000-000000000102"
OPERATION_STALE = "00000000-0000-4000-8000-000000000103"
OPERATION_HEARTBEAT = "00000000-0000-4000-8000-000000000104"


def epoch_ms() -> int:
    return int(time.time() * 1000)


def authority_scope(suffix: str) -> dict:
    """The desktop-only ``(lineage, target, app)`` scope; it has no device_id."""
    return {
        "target_lineage_id": f"desktop-lineage-{suffix}",
        "target_id": f"desktop-target-{suffix}",
        "app_id": f"desktop-app-{suffix}",
    }


def binding(suffix: str) -> dict:
    return {
        "authority_scope": authority_scope(suffix),
        "session_id": f"desktop-session-{suffix}",
        "daemon_boot_id": f"boot-{suffix}",
        "daemon_instance_id": f"daemon-{suffix}",
        "backend_instance_id": f"backend-{suffix}",
        "transport_generation": 1,
    }


def evidence() -> dict:
    return {
        "evidence_id": "evidence-desktop-1",
        "kind": "mock_contract",
        "source": "desktop-api-contract",
        "source_version": "1",
        "observed_at_ms": 1_000,
        "hash": "00" * 32,
        "interpretation": "deterministic hosted-lane evidence, not a real device",
    }


def envelope(op: str, request: dict, suffix: str, tag: str | None = None) -> dict:
    name = tag or op
    return {
        "op": op,
        "api_version": DESKTOP_API_VERSION,
        "request_id": f"req-{name}-{suffix}",
        "correlation_id": f"corr-{name}-{suffix}",
        "request": request,
    }


def connect_request(suffix: str, claim_id: str) -> dict:
    return envelope(
        "connect",
        {
            "binding": binding(suffix),
            "claim_id": claim_id,
            "actor_id": ACTOR,
            "allowed_actions": ["observe", "act", "human_takeover", "emergency_fence"],
            "capability_evidence_hash": "11" * 32,
            "backend_exclusivity": evidence(),
            "requested_claim_ttl_ms": 30_000,
        },
        suffix,
    )


def activate_request(suffix: str, claim_id: str, claim_epoch: int, fence_epoch: int) -> dict:
    return envelope(
        "activate",
        {
            "binding": binding(suffix),
            "claim_id": claim_id,
            "claim_epoch": claim_epoch,
            "fence_epoch": fence_epoch,
        },
        suffix,
    )


def lease_request(
    suffix: str,
    claim_id: str,
    claim_epoch: int,
    fence_epoch: int,
    operation: dict,
) -> dict:
    return envelope(
        "lease",
        {
            "binding": binding(suffix),
            "claim_id": claim_id,
            "claim_epoch": claim_epoch,
            "fence_epoch": fence_epoch,
            "operation": operation,
        },
        suffix,
    )


def submit_request(
    suffix: str,
    claim_id: str,
    claim_epoch: int,
    fence_epoch: int,
    session_generation: int,
    operation_id: str,
    idempotency_key: str,
) -> dict:
    return envelope(
        "submit",
        {
            "binding": binding(suffix),
            "session_generation": session_generation,
            "claim_id": claim_id,
            "claim_epoch": claim_epoch,
            "fence_epoch": fence_epoch,
            "actor": {"actor_id": ACTOR},
            "action": {"action": "tap", "x": 3, "y": 4},
            "operation_id": operation_id,
            "idempotency_key": idempotency_key,
        },
        suffix,
    )


def heartbeat_request(suffix: str, claim_id: str, claim_epoch: int) -> dict:
    return envelope(
        "heartbeat",
        {
            "binding": binding(suffix),
            "claim_id": claim_id,
            "claim_epoch": claim_epoch,
        },
        suffix,
    )


def fence_request(
    suffix: str, expected_fence_epoch: int, next_fence_epoch: int, trigger: str
) -> dict:
    return envelope(
        "fence",
        {
            "binding": binding(suffix),
            "expected_fence_epoch": expected_fence_epoch,
            "next_fence_epoch": next_fence_epoch,
            "trigger": trigger,
        },
        suffix,
        tag=f"fence-{trigger}",
    )


def release_request(suffix: str) -> dict:
    return envelope("release", {"binding": binding(suffix)}, suffix)


def audit_request(suffix: str, actor_id: str, limit: int = 50) -> dict:
    return envelope(
        "audit_summary",
        {"actor_id": actor_id, "limit": limit},
        suffix,
    )


def takeover_request(suffix: str, request: dict | None = None) -> dict:
    return envelope("human_takeover", request or {}, suffix)


class DesktopDaemon:
    """A real ``--backend desktop`` daemon on a free loopback port.

    Construction fails closed, loudly. A missing binary, an exited daemon, or a
    listener that never accepts are all non-zero exits with the daemon's own
    stderr; there is no skip.
    """

    def __init__(self) -> None:
        require_binary(DAEMON)
        self.port = free_port()
        self.addr = f"127.0.0.1:{self.port}"
        self.proc = subprocess.Popen(
            [
                str(DAEMON),
                "--backend",
                "desktop",
                "--desktop-platform",
                "linux",
                "--desktop-mode",
                "mock",
                "--desktop-store",
                "memory",
                "--desktop-api",
                self.addr,
            ],
            cwd=ROOT,
            stdout=subprocess.DEVNULL,
            stderr=subprocess.PIPE,
        )
        try:
            wait_tcp(self.port, self.proc)
        except Exception:
            self.stop()
            raise

    def rpc(self, request) -> dict:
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
    # A raw DesktopApiReply omits `error` on success; a Phase1Result (MCP/CLI)
    # serializes it as null. Neither may carry an error.
    assert reply.get("error") is None, reply
    return reply["outcome"]["outcome"]


def error_code(reply: dict) -> str:
    assert reply.get("outcome") is None, reply
    return reply["error"]["code"]


def assert_capabilities_are_honest(reply: dict) -> None:
    """``capabilities`` must report the honest Phase 1 desktop limitations."""
    assert outcome_tag(reply) == "capabilities"
    host = reply["outcome"]["host"]
    assert host["control_direction"] == "local_desktop", host
    assert host["api_version"] == DESKTOP_API_VERSION, host
    assert host["mode"] == "mock", host
    assert host["platform"] in ("macos", "windows", "linux"), host
    assert host["store"] == "memory", host
    # These are the honest values, not incidental ones: the Phase 1 desktop
    # store is in-memory (no durable claim/lease/fence/idempotency state) and
    # this API grants no human identity (takeover can never succeed here).
    assert host["store_durable"] is False, host
    assert host["human_takeover_over_api"] is False, host
    limitations = host["limitations"]
    assert len(limitations) == 5, limitations
    joined = " ".join(limitations)
    for expected in (
        "in-memory and non-durable",
        "No desktop human credential",
        "Accessibility-tree observation is not implemented",
        "Screen capture is not implemented",
        "Connected-computer (Direction D)",
    ):
        assert expected in joined, (expected, joined)
    assert isinstance(host["capabilities"], list) and host["capabilities"], host


def assert_heartbeat_accepted(reply: dict, *, surface: str) -> None:
    """The heartbeat route works in the deterministic mock-backend lane.

    This is lane evidence, not device evidence: no real desktop session was
    observed. It asserts that the daemon's own authority accepted the renewal
    (a served route that always refuses is the defect this contract caught
    before the fix), and that the reply carries a positive expiry.
    """
    assert outcome_tag(reply) == "heartbeat", (surface, reply)
    expires_at = reply["outcome"]["expires_at"]
    assert isinstance(expires_at, int) and expires_at > 0, (surface, reply)


def assert_takeover_is_refused(reply: dict) -> None:
    """The expected lane behaviour: a policy refusal, never a schema error.

    Phase 1 has no desktop human credential provider, so this route can never
    succeed. The distinct refusal is what lets a harness stop instead of
    retrying a generic invalid-request error in a loop. It is NOT evidence that
    desktop human takeover works.
    """
    # A raw DesktopApiReply omits `outcome` on failure; a Phase1Result (MCP/CLI)
    # serializes it as null. Neither may carry a successful outcome.
    assert reply.get("outcome") is None, reply
    error = reply["error"]
    code = error["code"]
    # The daemon's stable reason is `error.reason` on the raw wire and is
    # carried as `error.detail` by the MCP/CLI Phase1Result projection.
    reason = error.get("reason", error.get("detail"))
    assert code == "human_action_not_authorized", reply
    assert reason == "desktop_human_takeover_not_available", reply
    assert error["retryable"] is False, reply
    assert code != "invalid_request", reply


def raw_wire_contract() -> None:
    with DesktopDaemon() as daemon:
        # --- Closed DTO enforcement, before any authority exists. ---
        assert error_code(
            daemon.rpc(envelope("recover", {"unexpected": True}, "dto"))
        ) == "invalid_request"

        bad_top_level = envelope("recover", {}, "dto")
        bad_top_level["unexpected"] = True
        assert error_code(daemon.rpc(bad_top_level)) == "invalid_request"

        # The phone API's op namespace is disjoint: a phone op is not a desktop
        # route and must be a schema refusal, not a silently accepted call.
        phone_op = {
            "api_version": DESKTOP_API_VERSION,
            "op": "claim_open",
            "request_id": "req-phone-op-dto",
            "correlation_id": "corr-phone-op-dto",
            "request": {},
        }
        assert error_code(daemon.rpc(phone_op)) == "invalid_request"

        wrong_version = envelope("recover", {}, "version")
        wrong_version["api_version"] = "2"
        reply = daemon.rpc(wrong_version)
        assert error_code(reply) == "protocol_version_mismatch", reply
        assert reply["error"]["reason"] == "desktop_api_version_mismatch:2", reply

        reply = daemon.rpc("x" * (MAX_REQUEST_BYTES + 1))
        assert error_code(reply) == "invalid_request", reply
        assert reply["error"]["reason"] == "desktop_request_too_large", reply

        # None of the rejected surfaces created authority: this lineage and
        # claim now connect successfully on the same daemon.
        recovered = daemon.rpc(envelope("recover", {}, "raw"))
        assert outcome_tag(recovered) == "recovered", recovered

        assert_capabilities_are_honest(
            daemon.rpc(envelope("capabilities", {}, "raw"))
        )

        # --- The desktop authority route sequence, over a real socket. ---
        connected = daemon.rpc(connect_request("raw", "claim-raw-1"))
        assert outcome_tag(connected) == "connected", connected
        out = connected["outcome"]
        claim_epoch = out["claim_epoch"]
        session_generation = out["session_generation"]
        fence_epoch = out["fence_epoch"]
        assert claim_epoch == 1, out
        assert session_generation == 1, out
        assert fence_epoch == 1, out

        activated = daemon.rpc(
            activate_request("raw", "claim-raw-1", claim_epoch, fence_epoch)
        )
        assert outcome_tag(activated) == "activated", activated
        assert activated["outcome"]["session_generation"] == session_generation
        assert activated["outcome"]["claim_epoch"] == claim_epoch
        assert activated["outcome"]["fence_epoch"] == fence_epoch

        lease_id = "lease-raw-1"
        leased = daemon.rpc(
            lease_request(
                "raw",
                "claim-raw-1",
                claim_epoch,
                fence_epoch,
                {
                    "operation": "issue",
                    "lease_id": lease_id,
                    "ttl_ms": 10_000,
                    "allowed_actions": ["act"],
                },
            )
        )
        assert outcome_tag(leased) == "lease_changed", leased
        assert leased["outcome"]["lease_id"] == lease_id
        assert leased["outcome"]["state"] == "active"

        submitted = daemon.rpc(
            submit_request(
                "raw",
                "claim-raw-1",
                claim_epoch,
                fence_epoch,
                session_generation,
                OPERATION_ONE,
                "idempotency-raw-1",
            )
        )
        assert outcome_tag(submitted) == "submitted", submitted
        assert submitted["outcome"]["disposition"] == "dispatched", submitted
        record = submitted["outcome"]["record"]
        # The runtime, not the transport, produced this record: it carries the
        # session/claim/epoch this daemon granted on connect.
        assert record["original_scope"]["session_id"] == "desktop-session-raw"
        assert record["original_scope"]["claim_id"] == "claim-raw-1"
        assert record["original_scope"]["claim_epoch"] == claim_epoch
        assert record["original_scope"]["fence_epoch"] == fence_epoch
        assert record["actor_id"] == ACTOR

        status = daemon.rpc(envelope("status", {}, "raw"))
        assert outcome_tag(status) == "status", status
        assert status["outcome"]["authority_status"] == "available", status
        assert status["outcome"]["host"]["store_durable"] is False, status
        assert status["outcome"]["host"]["human_takeover_over_api"] is False, status

        # The heartbeat route must succeed. Sleep first so the elapsed interval
        # is provably nonzero: a zero-elapsed heartbeat is exactly the case that
        # hid the old defect, because the broken arithmetic only moved
        # `expires_at` and the lifetime grew by the elapsed interval.
        time.sleep(0.05)
        heartbeat = daemon.rpc(
            heartbeat_request("raw", "claim-raw-1", claim_epoch)
        )
        assert_heartbeat_accepted(heartbeat, surface="raw wire")
        # The renewed claim is still valid: this submit needs a live claim (and
        # the lease issued above), so it fails if renewal revoked or broke it.
        after_heartbeat = daemon.rpc(
            submit_request(
                "raw",
                "claim-raw-1",
                claim_epoch,
                fence_epoch,
                session_generation,
                OPERATION_HEARTBEAT,
                "idempotency-raw-heartbeat",
            )
        )
        assert outcome_tag(after_heartbeat) == "submitted", after_heartbeat
        assert (
            after_heartbeat["outcome"]["disposition"] == "dispatched"
        ), after_heartbeat

        # Negative: the route is not unconditionally accepted. A heartbeat with
        # a claim epoch the authority never granted is still refused. (The
        # tighter lifetime ceiling is a snapshot invariant the wire cannot
        # fabricate; it is asserted by the runtime regression named in the
        # module docstring, so this is not the whole boundary proof.)
        stale_epoch = daemon.rpc(
            envelope(
                "heartbeat",
                {
                    "binding": binding("raw"),
                    "claim_id": "claim-raw-1",
                    "claim_epoch": claim_epoch + 1,
                },
                "raw-stale-epoch",
            )
        )
        assert error_code(stale_epoch) == "stale_claim", stale_epoch

        summary = daemon.rpc(audit_request("raw", ACTOR))
        assert outcome_tag(summary) == "audit_summary", summary
        records = summary["outcome"]["records"]
        assert records, summary
        # The runtime's own audit ledger, not the transport, attributed these
        # records to the session this daemon granted.
        assert any(
            record["session_id"] == "desktop-session-raw" for record in records
        ), summary
        assert summary["outcome"]["truncated"] is False, summary

        # --- Honest refusal over the wire. ---
        assert_takeover_is_refused(daemon.rpc(takeover_request("raw")))
        # A phone-shaped actor/credential payload is still a policy refusal:
        # the daemon ignores the content and never grants authority.
        assert_takeover_is_refused(
            daemon.rpc(
                takeover_request(
                    "raw-credential",
                    {
                        "binding": binding("raw"),
                        "actor": {"actor_id": "must-not-be-read"},
                        "credential": {"credential_id": "must-not-be-read"},
                    },
                )
            )
        )
        # The refusal is recorded so an operator can see the gated attempt.
        refusals = daemon.rpc(audit_request("raw-2", ACTOR))["outcome"]["refusals"]
        assert any(record["route"] == "human_takeover" for record in refusals), refusals

        fenced = daemon.rpc(
            fence_request("raw", fence_epoch, fence_epoch + 1, "emergency_fence")
        )
        assert outcome_tag(fenced) == "fenced", fenced
        assert fenced["outcome"]["previous_fence_epoch"] == fence_epoch
        assert fenced["outcome"]["fence_epoch"] == fence_epoch + 1

        released = daemon.rpc(release_request("raw"))
        assert outcome_tag(released) == "released", released
        assert released["outcome"]["fence_epoch"] > fence_epoch + 1

        # The released session is really gone: the same claim/epoch cannot
        # dispatch again. This is the runtime-state proof, not a reply check.
        stale = daemon.rpc(
            submit_request(
                "raw",
                "claim-raw-1",
                claim_epoch,
                fence_epoch,
                session_generation,
                OPERATION_STALE,
                "idempotency-raw-stale",
            )
        )
        assert error_code(stale) in ("stale_fence", "stale_session", "stale_claim"), stale

        # A non-emergency trigger gets its own stable refusal, over the wire.
        for trigger in ("claim_lost", "human_takeover"):
            refused = daemon.rpc(
                fence_request("raw", fence_epoch, fence_epoch + 1, trigger)
            )
            assert error_code(refused) == "permission_denied", refused
            assert (
                refused["error"]["reason"]
                == f"desktop_fence_trigger_{trigger}_not_available"
            ), refused


def non_loopback_is_refused() -> None:
    require_binary(DAEMON)
    port = free_port()
    completed = subprocess.run(
        [
            str(DAEMON),
            "--backend",
            "desktop",
            "--desktop-api",
            f"0.0.0.0:{port}",
        ],
        cwd=ROOT,
        capture_output=True,
        text=True,
        timeout=10,
    )
    assert completed.returncode == 2, (completed.returncode, completed.stderr)
    assert "loopback" in completed.stderr, completed.stderr


class DesktopMcp:
    """Minimal JSON-RPC stdio client for the real ``mgo-mcp --desktop`` server."""

    def __init__(self, addr: str) -> None:
        require_binary(MCP)
        env = os.environ.copy()
        env["MGO_DESKTOP_API_ADDR"] = addr
        env["PYTHONDONTWRITEBYTECODE"] = "1"
        self.proc = subprocess.Popen(
            [str(MCP), "--desktop"],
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
    with DesktopDaemon() as daemon, DesktopMcp(daemon.addr) as mcp:

        def reached(name: str, arguments: dict) -> dict:
            # A transport failure would report delivery "not_sent" or code
            # "backend_disconnected"; either means the tool missed the listener.
            result = mcp.call(name, arguments)
            code = (result.get("error") or {}).get("code")
            assert code != "backend_disconnected", (name, result)
            assert result["delivery"] == "response_received", (name, result)
            return result

        recovered = reached("mgo_desktop_recover", {"api_version": DESKTOP_API_VERSION})
        assert recovered["outcome"]["outcome"] == "recovered", recovered

        capabilities = reached(
            "mgo_desktop_capabilities", {"api_version": DESKTOP_API_VERSION}
        )
        assert_capabilities_are_honest(capabilities)

        status = reached("mgo_desktop_status", {"api_version": DESKTOP_API_VERSION})
        assert status["outcome"]["outcome"] == "status", status
        assert status["outcome"]["authority_status"] == "available", status

        suffix = "mcp"
        claim_id = "claim-mcp-1"
        connected = reached(
            "mgo_desktop_connect",
            {
                "api_version": DESKTOP_API_VERSION,
                "binding": binding(suffix),
                "claim_id": claim_id,
                "actor_id": ACTOR,
                "allowed_actions": ["observe", "act", "human_takeover", "emergency_fence"],
                "capability_evidence_hash": "11" * 32,
                "backend_exclusivity": evidence(),
                "requested_claim_ttl_ms": 30_000,
            },
        )
        assert connected["outcome"]["outcome"] == "connected", connected
        out = connected["outcome"]
        claim_epoch = out["claim_epoch"]
        session_generation = out["session_generation"]
        fence_epoch = out["fence_epoch"]

        activated = reached(
            "mgo_desktop_activate",
            {
                "api_version": DESKTOP_API_VERSION,
                "binding": binding(suffix),
                "claim_id": claim_id,
                "claim_epoch": claim_epoch,
                "fence_epoch": fence_epoch,
            },
        )
        assert activated["outcome"]["outcome"] == "activated", activated

        lease_id = "lease-mcp-1"
        leased = reached(
            "mgo_desktop_lease",
            {
                "api_version": DESKTOP_API_VERSION,
                "binding": binding(suffix),
                "claim_id": claim_id,
                "claim_epoch": claim_epoch,
                "fence_epoch": fence_epoch,
                "operation": {
                    "operation": "issue",
                    "lease_id": lease_id,
                    "ttl_ms": 10_000,
                    "allowed_actions": ["act"],
                },
            },
        )
        assert leased["outcome"]["outcome"] == "lease_changed", leased
        assert leased["outcome"]["lease_id"] == lease_id

        submitted = reached(
            "mgo_desktop_submit",
            {
                "api_version": DESKTOP_API_VERSION,
                "binding": binding(suffix),
                "session_generation": session_generation,
                "claim_id": claim_id,
                "claim_epoch": claim_epoch,
                "fence_epoch": fence_epoch,
                "actor": {"actor_id": ACTOR},
                "action": {"action": "tap", "x": 7, "y": 8},
                "operation_id": OPERATION_ONE,
                "idempotency_key": "idempotency-mcp-1",
            },
        )
        assert submitted["outcome"]["outcome"] == "submitted", submitted
        assert submitted["outcome"]["disposition"] == "dispatched", submitted
        assert (
            submitted["outcome"]["record"]["original_scope"]["session_id"]
            == "desktop-session-mcp"
        ), submitted

        # The tool reaches the live daemon AND the heartbeat succeeds. The sleep
        # guarantees a nonzero elapsed interval, the case the old arithmetic
        # could never satisfy.
        time.sleep(0.05)
        heartbeat = reached(
            "mgo_desktop_heartbeat",
            {
                "api_version": DESKTOP_API_VERSION,
                "binding": binding(suffix),
                "claim_id": claim_id,
                "claim_epoch": claim_epoch,
            },
        )
        assert_heartbeat_accepted(heartbeat, surface="MCP mgo_desktop_heartbeat")
        # The renewed claim is still valid for real work through the same tool.
        after_heartbeat = reached(
            "mgo_desktop_submit",
            {
                "api_version": DESKTOP_API_VERSION,
                "binding": binding(suffix),
                "session_generation": session_generation,
                "claim_id": claim_id,
                "claim_epoch": claim_epoch,
                "fence_epoch": fence_epoch,
                "actor": {"actor_id": ACTOR},
                "action": {"action": "tap", "x": 11, "y": 12},
                "operation_id": OPERATION_HEARTBEAT,
                "idempotency_key": "idempotency-mcp-heartbeat",
            },
        )
        assert after_heartbeat["outcome"]["outcome"] == "submitted", after_heartbeat
        assert after_heartbeat["outcome"]["disposition"] == "dispatched", after_heartbeat
        # Negative: the MCP projection is faithful, not just the happy path. A
        # stale claim epoch is refused through the tool as well. `reached`
        # still holds: the refusal reaches the daemon and comes back as a
        # response, not a backend_disconnected transport failure.
        stale_epoch = reached(
            "mgo_desktop_heartbeat",
            {
                "api_version": DESKTOP_API_VERSION,
                "binding": binding(suffix),
                "claim_id": claim_id,
                "claim_epoch": claim_epoch + 1,
            },
        )
        assert (
            (stale_epoch.get("error") or {}).get("code") == "stale_claim"
        ), stale_epoch

        summary = reached(
            "mgo_desktop_audit_summary",
            {"api_version": DESKTOP_API_VERSION, "actor_id": ACTOR, "limit": 50},
        )
        assert summary["outcome"]["outcome"] == "audit_summary", summary
        assert summary["outcome"]["records"], summary
        assert any(
            record["session_id"] == "desktop-session-mcp"
            for record in summary["outcome"]["records"]
        ), summary

        # Expected lane behaviour: always refused, never granted.
        assert_takeover_is_refused(
            reached("mgo_desktop_human_takeover", {"api_version": DESKTOP_API_VERSION})
        )

        fenced = reached(
            "mgo_desktop_fence",
            {
                "api_version": DESKTOP_API_VERSION,
                "binding": binding(suffix),
                "expected_fence_epoch": fence_epoch,
                "next_fence_epoch": fence_epoch + 1,
                "trigger": "emergency_fence",
            },
        )
        assert fenced["outcome"]["outcome"] == "fenced", fenced

        released = reached(
            "mgo_desktop_release",
            {"api_version": DESKTOP_API_VERSION, "binding": binding(suffix)},
        )
        assert released["outcome"]["outcome"] == "released", released


def cli_call(addr: str, command: str, payload: dict) -> tuple[int, dict]:
    require_binary(CLI)
    env = os.environ.copy()
    env["MGO_DESKTOP_API_ADDR"] = addr
    env["PYTHONDONTWRITEBYTECODE"] = "1"
    completed = subprocess.run(
        [str(CLI), "desktop", command, "--json", json.dumps(payload)],
        cwd=ROOT,
        env=env,
        capture_output=True,
        text=True,
        timeout=30,
    )
    assert completed.stdout.strip(), (command, completed.returncode, completed.stderr)
    return completed.returncode, json.loads(completed.stdout)


def cli_reaches_the_daemon() -> None:
    with DesktopDaemon() as daemon:
        addr = daemon.addr

        def reached(command: str, payload: dict) -> dict:
            code, result = cli_call(addr, command, payload)
            assert code == 0, (command, code, result)
            assert result["delivery"] == "response_received", (command, result)
            assert result["error"] is None, (command, result)
            return result

        suffix = "cli"
        claim_id = "claim-cli-1"

        recovered = reached("recover", {"api_version": DESKTOP_API_VERSION})
        assert recovered["outcome"]["outcome"] == "recovered", recovered

        capabilities = reached("capabilities", {"api_version": DESKTOP_API_VERSION})
        assert_capabilities_are_honest(capabilities)

        status = reached("status", {"api_version": DESKTOP_API_VERSION})
        assert status["outcome"]["outcome"] == "status", status

        connected = reached(
            "connect",
            {
                "api_version": DESKTOP_API_VERSION,
                "binding": binding(suffix),
                "claim_id": claim_id,
                "actor_id": ACTOR,
                "allowed_actions": ["observe", "act", "human_takeover", "emergency_fence"],
                "capability_evidence_hash": "11" * 32,
                "backend_exclusivity": evidence(),
                "requested_claim_ttl_ms": 30_000,
            },
        )
        assert connected["outcome"]["outcome"] == "connected", connected
        out = connected["outcome"]
        claim_epoch = out["claim_epoch"]
        session_generation = out["session_generation"]
        fence_epoch = out["fence_epoch"]

        activated = reached(
            "activate",
            {
                "api_version": DESKTOP_API_VERSION,
                "binding": binding(suffix),
                "claim_id": claim_id,
                "claim_epoch": claim_epoch,
                "fence_epoch": fence_epoch,
            },
        )
        assert activated["outcome"]["outcome"] == "activated", activated

        leased = reached(
            "lease",
            {
                "api_version": DESKTOP_API_VERSION,
                "binding": binding(suffix),
                "claim_id": claim_id,
                "claim_epoch": claim_epoch,
                "fence_epoch": fence_epoch,
                "operation": {
                    "operation": "issue",
                    "lease_id": "lease-cli-1",
                    "ttl_ms": 10_000,
                    "allowed_actions": ["act"],
                },
            },
        )
        assert leased["outcome"]["outcome"] == "lease_changed", leased

        submitted = reached(
            "submit",
            {
                "api_version": DESKTOP_API_VERSION,
                "binding": binding(suffix),
                "session_generation": session_generation,
                "claim_id": claim_id,
                "claim_epoch": claim_epoch,
                "fence_epoch": fence_epoch,
                "actor": {"actor_id": ACTOR},
                "action": {"action": "tap", "x": 9, "y": 10},
                "operation_id": OPERATION_TWO,
                "idempotency_key": "idempotency-cli-1",
            },
        )
        assert submitted["outcome"]["outcome"] == "submitted", submitted
        assert submitted["outcome"]["disposition"] == "dispatched", submitted

        # The command reaches the live listener AND the heartbeat succeeds.
        time.sleep(0.05)
        heartbeat = reached(
            "heartbeat",
            {
                "api_version": DESKTOP_API_VERSION,
                "binding": binding(suffix),
                "claim_id": claim_id,
                "claim_epoch": claim_epoch,
            },
        )
        assert_heartbeat_accepted(heartbeat, surface="CLI mgo desktop heartbeat")
        # The renewed claim is still valid for real work through the CLI.
        after_heartbeat = reached(
            "submit",
            {
                "api_version": DESKTOP_API_VERSION,
                "binding": binding(suffix),
                "session_generation": session_generation,
                "claim_id": claim_id,
                "claim_epoch": claim_epoch,
                "fence_epoch": fence_epoch,
                "actor": {"actor_id": ACTOR},
                "action": {"action": "tap", "x": 13, "y": 14},
                "operation_id": OPERATION_HEARTBEAT,
                "idempotency_key": "idempotency-cli-heartbeat",
            },
        )
        assert after_heartbeat["outcome"]["outcome"] == "submitted", after_heartbeat
        assert after_heartbeat["outcome"]["disposition"] == "dispatched", after_heartbeat
        # Negative: the CLI projection is faithful too. A stale claim epoch
        # exits nonzero with the daemon's stale_claim refusal. The CLI
        # `reached` helper asserts exit code 0 and no error, which a refusal
        # cannot satisfy, so this uses the raw call and mirrors the nonzero
        # exit assertion this patch replaced.
        stale_epoch_code, stale_epoch = cli_call(
            addr,
            "heartbeat",
            {
                "api_version": DESKTOP_API_VERSION,
                "binding": binding(suffix),
                "claim_id": claim_id,
                "claim_epoch": claim_epoch + 1,
            },
        )
        assert stale_epoch_code != 0, stale_epoch
        assert stale_epoch["delivery"] == "response_received", stale_epoch
        assert stale_epoch["error"]["code"] == "stale_claim", stale_epoch

        summary = reached(
            "audit-summary",
            {"api_version": DESKTOP_API_VERSION, "actor_id": ACTOR, "limit": 50},
        )
        assert summary["outcome"]["outcome"] == "audit_summary", summary

        # Expected lane behaviour: the command fails with the distinct refusal.
        code, takeover = cli_call(
            addr, "human-takeover", {"api_version": DESKTOP_API_VERSION}
        )
        assert code != 0, takeover
        assert_takeover_is_refused({"error": takeover["error"]})
        assert takeover["delivery"] == "response_received", takeover

        fenced = reached(
            "fence",
            {
                "api_version": DESKTOP_API_VERSION,
                "binding": binding(suffix),
                "expected_fence_epoch": fence_epoch,
                "next_fence_epoch": fence_epoch + 1,
                "trigger": "emergency_fence",
            },
        )
        assert fenced["outcome"]["outcome"] == "fenced", fenced

        released = reached(
            "release",
            {"api_version": DESKTOP_API_VERSION, "binding": binding(suffix)},
        )
        assert released["outcome"]["outcome"] == "released", released


def main() -> None:
    raw_wire_contract()
    non_loopback_is_refused()
    mcp_reaches_the_daemon()
    cli_reaches_the_daemon()
    print(
        "desktop API listener contract: twelve closed routes served over a real "
        "loopback socket; connect/activate/lease/submit/status/release reach the "
        "shared authority runtime with runtime-state proof and post-release "
        "refusal; unknown field, phone-namespace op, wrong api_version and "
        "oversized body rejected with no authority created; non-loopback bind "
        "refused; human_takeover returns the expected distinct policy refusal "
        "(Phase 1 has no desktop human credential; takeover is NOT available); "
        "all twelve mgo_desktop_* MCP tools and all twelve mgo desktop CLI "
        "commands reach the live listener; a heartbeat after a nonzero elapsed "
        "interval is accepted on all three surfaces and leaves the claim valid "
        "(deterministic mock-backend lane evidence, not real-desktop evidence); "
        "the snapshot lifetime ceiling is not relaxed"
    )


if __name__ == "__main__":
    main()
