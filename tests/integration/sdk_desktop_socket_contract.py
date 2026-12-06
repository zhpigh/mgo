#!/usr/bin/env python3
"""Prove the external SDK's ``desktop()`` path reaches the live daemon listener.

The daemon side of the twelve closed desktop routes is proven over a real
loopback socket by ``desktop_api_contract.py``. This contract proves the *SDK*
side: an out-of-tree consumer builds against ``sdk/mgo-sdk`` and drives
``MgoSdk::desktop`` (and the additive ``desktop_with_api_version``) through the
SDK's re-exported ``DesktopTcpTransport`` to a real
``mgo-daemon --backend desktop`` listener.

It proves two different things, and keeps them distinct:

* **On the wire.** All twelve ``DesktopApiRoute`` values reach the daemon's own
  authority runtime. A success carries the route's own outcome tag and payload
  (``connected``, ``activated``, ``lease_changed``, ``submitted``,
  ``audit_summary``, ``fenced``, ``released``, ``recovered``,
  ``capabilities``, ``status``, ``heartbeat``); a daemon authority refusal carries
  ``delivery == response_received``. A ``backend_disconnected`` or a
  ``not_sent`` delivery is a failure here, not a pass. The daemon's closed wire
  contract is also proven on what the daemon itself receives: an unknown field,
  a wrong ``api_version`` and an oversized raw line are refused by the
  listener, and the refused surfaces create no authority.
* **Before the wire.** The SDK refuses an unknown field (closed-DTO decode), an
  oversized body (its own ``MAX_DESKTOP_API_REQUEST_BYTES`` check) and a wrong
  ``api_version`` locally, with ``retryable == false`` and
  ``delivery == not_sent``. These are pre-transport refusals, not daemon
  refusals; the contract proves no authority was created by connecting the same
  lineage afterwards on the same daemon.

**Expected lane refusals, asserted rather than hidden.** Phase 1 has no desktop
human credential provider, so ``human_takeover`` always returns the distinct
``human_action_not_authorized`` refusal. The ``heartbeat`` route is a working
authority transition in the deterministic mock-backend lane: after a nonzero
elapsed interval the renewal is accepted with a positive ``expires_at``, and a
heartbeat carrying a claim epoch the authority never granted is refused with
``stale_claim``. The policy refusal arrives with ``delivery == response_received``,
which keeps it apart from a transport failure. This contract proves the SDK
path reaches the daemon authority for both outcomes; it is NOT evidence that a
real desktop session heartbeats correctly or that desktop takeover works.

The daemon runs the mock desktop backend with the in-memory store. No real
desktop session, device, credential, account, or external network service is
used. The example is built and run in a temporary directory outside the
repository, exactly as ``sdk_phone_socket_contract.py`` does for the phone path.

There is no skip path: a missing daemon binary, a failed bind, a failed cargo
build, or a missing driver marker fails the contract.
"""
import sys

sys.dont_write_bytecode = True

import json
import os
import shutil
import subprocess
import tempfile
import time
from pathlib import Path

from harness import ROOT
from desktop_api_contract import (
    ACTOR,
    OPERATION_ONE,
    DesktopDaemon,
    activate_request,
    audit_request,
    connect_request,
    envelope,
    fence_request,
    heartbeat_request,
    lease_request,
    release_request,
    submit_request,
    takeover_request,
)

SDK = ROOT / "sdk/mgo-sdk"
EXAMPLE = ROOT / "sdk/example-desktop-socket"

DESKTOP_ROUTES = (
    "capabilities",
    "status",
    "audit_summary",
    "connect",
    "activate",
    "lease",
    "submit",
    "heartbeat",
    "fence",
    "human_takeover",
    "release",
    "recover",
)
OPERATION_STALE = "00000000-0000-4000-8000-000000000104"
OPERATION_HEARTBEAT = "00000000-0000-4000-8000-000000000105"
MAX_REQUEST_BYTES = 65_536  # mirrors MAX_DESKTOP_API_REQUEST_BYTES
SEEN_ROUTES: set[str] = set()


def fail(message: str) -> None:
    print(f"sdk desktop socket contract: FAIL: {message}", file=sys.stderr)
    raise SystemExit(1)


def read(path: Path) -> str:
    try:
        return path.read_text(encoding="utf-8")
    except (OSError, UnicodeDecodeError) as error:
        fail(f"cannot read {path.relative_to(ROOT)}: {error}")


def wire_body(envelope_object: dict) -> dict:
    """The SDK desktop body is the inner ``request`` object, not the envelope.

    The builders in ``desktop_api_contract.py`` return the daemon's
    ``{"op", "api_version", "request_id", "correlation_id", "request"}``
    envelope because that script speaks the raw wire. The SDK builds that
    envelope itself, so it takes the inner object.
    """
    return envelope_object["request"]


def call(
    case: str,
    route: str,
    body: dict,
    *,
    request_id: str | None = None,
    correlation_id: str | None = None,
    api_version: str | None = None,
    timeout_ms: int = 3_000,
) -> dict:
    SEEN_ROUTES.add(route)
    entry = {
        "case": case,
        "route": route,
        "request_id": request_id or f"sdk-{case}-request",
        "correlation_id": correlation_id or f"sdk-{case}-correlation",
        "body": body,
        "timeout_ms": timeout_ms,
    }
    if api_version is not None:
        entry["api_version"] = api_version
    return entry


def check_example_shape() -> None:
    manifest = read(EXAMPLE / "Cargo.toml")
    if "[workspace]" not in manifest:
        fail("the desktop-socket example must declare its own empty [workspace] root")
    if 'mgo-sdk = { path = "../mgo-sdk" }' not in manifest:
        fail("the desktop-socket example must depend on mgo-sdk by path")
    source = read(EXAMPLE / "src/main.rs")
    for forbidden in (
        "mgo_harness",
        "mgo_desktop_runtime",
        "mgo_core",
        "mgo_protocol",
    ):
        if forbidden in source:
            fail(f"the desktop-socket example reaches past the SDK into {forbidden}")
    if "mgo_sdk" not in source:
        fail("the desktop-socket example does not use the SDK")
    # The marker the driver must print is in the driver source. A contract that
    # accepts a marker nobody prints, or that never runs the driver, would
    # report a pass without proof; run_driver below requires exactly this line.
    if "SDK_DESKTOP_SOCKET_OK" not in source:
        fail("the desktop-socket example does not print its runtime marker")


def run_driver(daemon: DesktopDaemon, calls: list[dict]) -> list[dict]:
    """Build and run the out-of-tree driver against the live daemon socket.

    This is the same mechanism as ``sdk_phone_socket_contract.py``: every call
    creates a *fresh* temporary crate, copies the current committed driver
    source into it, runs ``cargo run`` (which executes the target even when the
    build is cached), and requires the runtime-printed marker as the last
    non-empty stdout line. A contract that could report success without running
    this driver would be worse than no contract, so the driver is never
    replaced by an imported helper or a prebuilt binary here.
    """
    with tempfile.TemporaryDirectory(prefix="mgo-sdk-desktop-socket-") as temporary:
        crate = Path(temporary)
        (crate / "src").mkdir()
        (crate / "Cargo.toml").write_text(
            "\n".join(
                (
                    "[package]",
                    'name = "mgo-sdk-desktop-socket-contract"',
                    'version = "0.0.0"',
                    'edition = "2021"',
                    "publish = false",
                    "",
                    "# This package is outside the mgo workspace.",
                    "[workspace]",
                    "",
                    "[dependencies]",
                    f'mgo-sdk = {{ path = "{SDK.as_posix()}" }}',
                    'serde_json = "1"',
                    "",
                )
            ),
            encoding="utf-8",
        )
        shutil.copyfile(EXAMPLE / "src/main.rs", crate / "src/main.rs")
        copied = (crate / "src/main.rs").read_text(encoding="utf-8")
        if copied != read(EXAMPLE / "src/main.rs"):
            fail("the driver source copied into the temporary crate does not match the example")

        environment = dict(os.environ)
        environment["MGO_DESKTOP_API_ADDR"] = f"127.0.0.1:{daemon.port}"
        environment.setdefault("CARGO_TARGET_DIR", str(ROOT / "target"))
        environment.setdefault("CARGO_BUILD_JOBS", "2")
        environment.setdefault("RUST_TEST_THREADS", "2")
        result = subprocess.run(
            [
                "cargo",
                "run",
                "--quiet",
                "--manifest-path",
                str(crate / "Cargo.toml"),
            ],
            cwd=str(crate),
            env=environment,
            input=json.dumps(calls),
            capture_output=True,
            text=True,
            timeout=900,
        )
        if result.returncode != 0:
            print(result.stdout, file=sys.stderr)
            print(result.stderr, file=sys.stderr)
            fail(f"the out-of-tree SDK desktop driver exited {result.returncode}")

        lines = [line for line in result.stdout.splitlines() if line.strip()]
        if not lines or lines[-1] != "SDK_DESKTOP_SOCKET_OK":
            print(result.stdout, file=sys.stderr)
            print(result.stderr, file=sys.stderr)
            fail("the out-of-tree SDK desktop driver did not report SDK_DESKTOP_SOCKET_OK")
        try:
            parsed = json.loads(lines[0])
        except json.JSONDecodeError as error:
            fail(f"the driver output was not JSON: {error}")
        if not isinstance(parsed, list) or len(parsed) != len(calls):
            fail(f"the driver returned {parsed!r} for {len(calls)} calls")
        return parsed


def reached(result: dict) -> dict:
    """Assert a result reached the daemon, whether it succeeded or was refused.

    A transport failure is ``backend_disconnected``/``not_sent``; either means
    the SDK never reached the daemon's authority runtime and must fail here.
    """
    if result.get("ok") is True:
        return result
    assert result["delivery"] == "response_received", result
    assert result["code"] != "backend_disconnected", result
    return result


def assert_capabilities_are_honest(outcome: dict) -> None:
    """``capabilities`` must report the honest Phase 1 desktop limitations."""
    assert outcome["outcome"] == "capabilities", outcome
    host = outcome["host"]
    assert host["control_direction"] == "local_desktop", host
    assert host["api_version"] == "1", host
    assert host["mode"] == "mock", host
    assert host["platform"] in ("macos", "windows", "linux"), host
    assert host["store"] == "memory", host
    assert host["store_durable"] is False, host
    assert host["human_takeover_over_api"] is False, host
    limitations = " ".join(host["limitations"])
    for expected in (
        "in-memory and non-durable",
        "No desktop human credential",
        "Accessibility-tree observation is not implemented",
        "Screen capture is not implemented",
        "Connected-computer (Direction D)",
    ):
        assert expected in limitations, (expected, limitations)


def sdk_local_refusals() -> None:
    """Pre-transport refusals: the SDK refuses these before any bytes are sent.

    Unknown fields fail the SDK's closed-DTO decode, an oversized body fails
    the SDK's own byte bound, and a wrong ``api_version`` fails its version
    check. All three therefore report ``delivery == not_sent``. The
    ``after_refusals`` connect proves the daemon's authority was untouched.
    """
    oversized = wire_body(connect_request("oversized", "claim-oversized"))
    oversized["actor_id"] = "x" * 70_000
    if len(json.dumps(oversized)) <= MAX_REQUEST_BYTES:
        fail("the oversized fixture is not actually over the SDK's byte limit")

    with DesktopDaemon() as daemon:
        results = run_driver(
            daemon,
            [
                call("unknown_field", "recover", {"unexpected": True}),
                call("oversized_body", "connect", oversized),
                call("wrong_version", "recover", {}, api_version="2"),
                # None of the refusals reached the daemon: this exact lineage
                # and claim connect afterwards on the same daemon.
                call(
                    "after_refusals",
                    "connect",
                    wire_body(connect_request("refusal", "claim-refusal")),
                ),
            ],
        )
        unknown, big, version, after = results
        for result in (unknown, big, version):
            assert result["ok"] is False, result
            assert result["retryable"] is False, result
            assert result["delivery"] == "not_sent", result
        assert unknown["code"] == "invalid_request", unknown
        assert big["code"] == "invalid_request", big
        assert version["code"] == "protocol_version_incompatible", version
        assert after["ok"] is True, after
        assert after["outcome"]["outcome"] == "connected", after


def daemon_closed_dto() -> None:
    """The daemon's own closed DTO refuses these on the wire.

    The SDK's byte bound and the daemon's byte bound are the same constant, so
    an oversized body cannot reach the daemon through the SDK. Prove the
    daemon's bound and its closed schema separately with raw socket writes that
    bypass the SDK, then prove the same daemon still serves a valid request.
    """
    with DesktopDaemon() as daemon:
        unknown = daemon.rpc(envelope("recover", {"unexpected": True}, "dto"))
        assert unknown.get("outcome") is None, unknown
        assert unknown["error"]["code"] == "invalid_request", unknown

        wrong_version = envelope("recover", {}, "dto-version")
        wrong_version["api_version"] = "2"
        wrong = daemon.rpc(wrong_version)
        assert wrong.get("outcome") is None, wrong
        assert wrong["error"]["code"] == "protocol_version_mismatch", wrong

        oversized = daemon.rpc("x" * (MAX_REQUEST_BYTES + 1))
        assert oversized.get("outcome") is None, oversized
        assert oversized["error"]["code"] == "invalid_request", oversized
        assert oversized["error"]["reason"] == "desktop_request_too_large", oversized

        # The refused surfaces created no authority: this lineage connects.
        connected = daemon.rpc(connect_request("dto", "claim-dto-1"))
        assert connected.get("error") is None, connected
        assert connected["outcome"]["outcome"] == "connected", connected


def sdk_daemon_wire_refusal() -> None:
    """On-the-wire refusals: the daemon refuses what actually reaches it.

    ``human_takeover`` is a valid closed-DTO body (its fields are optional), so
    the SDK serializes and sends it; the daemon's authority refuses it with the
    distinct policy code. The SDK reports ``delivery == response_received``,
    which keeps this apart from a pre-transport ``not_sent`` refusal.
    """
    with DesktopDaemon() as daemon:
        [refused] = run_driver(
            daemon,
            [call("wire_takeover", "human_takeover", wire_body(takeover_request("wire")))],
        )
        assert refused["ok"] is False, refused
        assert refused["code"] == "human_action_not_authorized", refused
        assert refused["retryable"] is False, refused
        # The daemon answered: this refusal happened on the wire.
        assert refused["delivery"] == "response_received", refused

        # The refused surface created no authority: this lineage connects.
        [after] = run_driver(
            daemon,
            [
                call(
                    "after_wire",
                    "connect",
                    wire_body(connect_request("after-wire", "claim-after-wire")),
                )
            ],
        )
        assert after["ok"] is True, after
        assert after["outcome"]["outcome"] == "connected", after


def sdk_route_walk() -> None:
    """All twelve routes, in the order the daemon authority requires."""
    suffix = "sdk"
    claim_id = "claim-sdk-1"
    with DesktopDaemon() as daemon:
        recovered, caps, status, connected = run_driver(
            daemon,
            [
                call("recover", "recover", {}),
                call("capabilities", "capabilities", {}),
                call("status", "status", {}),
                call(
                    "connect",
                    "connect",
                    wire_body(connect_request(suffix, claim_id,)),
                ),
            ],
        )
        assert reached(recovered)["ok"] is True, recovered
        assert recovered["outcome"]["outcome"] == "recovered", recovered
        assert reached(caps)["ok"] is True, caps
        assert_capabilities_are_honest(caps["outcome"])
        assert reached(status)["ok"] is True, status
        assert status["outcome"]["outcome"] == "status", status
        assert status["outcome"]["authority_status"] == "available", status
        assert status["outcome"]["host"]["store_durable"] is False, status
        assert status["outcome"]["host"]["human_takeover_over_api"] is False, status

        assert reached(connected)["ok"] is True, connected
        assert connected["outcome"]["outcome"] == "connected", connected
        out = connected["outcome"]
        claim_epoch = out["claim_epoch"]
        session_generation = out["session_generation"]
        fence_epoch = out["fence_epoch"]
        assert claim_epoch == 1, out
        assert session_generation == 1, out
        assert fence_epoch == 1, out

        # Bodies below are built before the second driver starts; the claim
        # requested the daemon's maximum TTL (30 s), and the cached build keeps
        # the gap between connect and this run well inside it.
        lease_id = "lease-sdk-1"
        activate = wire_body(
            activate_request(suffix, claim_id, claim_epoch, fence_epoch)
        )
        lease = wire_body(
            lease_request(
                suffix,
                claim_id,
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
        submit = wire_body(
            submit_request(
                suffix,
                claim_id,
                claim_epoch,
                fence_epoch,
                session_generation,
                OPERATION_ONE,
                "idempotency-sdk-1",
            )
        )
        heartbeat = wire_body(heartbeat_request(suffix, claim_id, claim_epoch))
        # A heartbeat must follow a nonzero elapsed interval: the old defect
        # was hidden by a same-instant renewal, and PR #26 now requires the
        # new expiry to strictly exceed the previous one.
        time.sleep(0.05)
        after_heartbeat = wire_body(
            submit_request(
                suffix,
                claim_id,
                claim_epoch,
                fence_epoch,
                session_generation,
                OPERATION_HEARTBEAT,
                "idempotency-sdk-heartbeat",
            )
        )
        # Negative: the route is not unconditionally accepted. A claim epoch
        # the daemon never granted is refused by the authority itself.
        stale_epoch_heartbeat = wire_body(
            heartbeat_request(suffix, claim_id, claim_epoch + 1)
        )
        summary = wire_body(audit_request(suffix, ACTOR))
        takeover = wire_body(takeover_request(suffix))
        fence = wire_body(
            fence_request(suffix, fence_epoch, fence_epoch + 1, "emergency_fence")
        )
        release = wire_body(release_request(suffix))
        stale = wire_body(
            submit_request(
                suffix,
                claim_id,
                claim_epoch,
                fence_epoch,
                session_generation,
                OPERATION_STALE,
                "idempotency-sdk-stale",
            )
        )

        (
            activated,
            leased,
            submitted,
            heartbeat_result,
            after_heartbeat_result,
            stale_epoch_result,
            summary_result,
            takeover_result,
            fenced,
            released,
            stale_result,
        ) = run_driver(
            daemon,
            [
                call("activate", "activate", activate),
                call("lease", "lease", lease),
                call("submit", "submit", submit),
                call("heartbeat", "heartbeat", heartbeat),
                call("after_heartbeat", "submit", after_heartbeat),
                call("stale_epoch_heartbeat", "heartbeat", stale_epoch_heartbeat),
                call("audit_summary", "audit_summary", summary),
                call("human_takeover", "human_takeover", takeover),
                call("fence", "fence", fence),
                call("release", "release", release),
                call("stale_submit", "submit", stale),
            ],
        )

        assert reached(activated)["ok"] is True, activated
        assert activated["outcome"]["outcome"] == "activated", activated
        assert activated["outcome"]["session_generation"] == session_generation
        assert activated["outcome"]["claim_epoch"] == claim_epoch
        assert activated["outcome"]["fence_epoch"] == fence_epoch

        assert reached(leased)["ok"] is True, leased
        assert leased["outcome"]["outcome"] == "lease_changed", leased
        assert leased["outcome"]["lease_id"] == lease_id, leased
        assert leased["outcome"]["state"] == "active", leased

        assert reached(submitted)["ok"] is True, submitted
        assert submitted["outcome"]["outcome"] == "submitted", submitted
        assert submitted["outcome"]["disposition"] == "dispatched", submitted
        record = submitted["outcome"]["record"]
        # The runtime, not the transport, produced this record: it carries the
        # session/claim/epoch this daemon granted on connect.
        assert record["original_scope"]["session_id"] == f"desktop-session-{suffix}", record
        assert record["original_scope"]["claim_id"] == claim_id, record
        assert record["original_scope"]["claim_epoch"] == claim_epoch, record
        assert record["original_scope"]["fence_epoch"] == fence_epoch, record

        # PR #26 fixed the heartbeat renewal arithmetic: the mock store slides
        # the whole claim window, so the route now succeeds in this lane. The
        # success outcome and positive expiry prove the daemon's authority
        # accepted the renewal, not that a real desktop session was observed.
        assert reached(heartbeat_result)["ok"] is True, heartbeat_result
        heartbeat_outcome = heartbeat_result["outcome"]
        assert heartbeat_outcome["outcome"] == "heartbeat", heartbeat_outcome
        expires_at = heartbeat_outcome["expires_at"]
        assert isinstance(expires_at, int) and expires_at > 0, heartbeat_outcome

        # The renewed claim is still usable for real work through the SDK.
        assert reached(after_heartbeat_result)["ok"] is True, after_heartbeat_result
        assert after_heartbeat_result["outcome"]["outcome"] == "submitted", after_heartbeat_result
        assert after_heartbeat_result["outcome"]["disposition"] == "dispatched", after_heartbeat_result

        # A heartbeat against an ungranted epoch is an authority refusal, with
        # delivery=response_received keeping it apart from a transport failure.
        assert reached(stale_epoch_result)["ok"] is False, stale_epoch_result
        assert stale_epoch_result["code"] == "stale_claim", stale_epoch_result
        assert stale_epoch_result["retryable"] is False, stale_epoch_result
        assert stale_epoch_result["delivery"] == "response_received", stale_epoch_result

        assert reached(summary_result)["ok"] is True, summary_result
        assert summary_result["outcome"]["outcome"] == "audit_summary", summary_result
        records = summary_result["outcome"]["records"]
        assert records, summary_result
        assert any(
            record["session_id"] == f"desktop-session-{suffix}" for record in records
        ), summary_result
        assert summary_result["outcome"]["truncated"] is False, summary_result

        # Expected lane behaviour: always refused, never granted. The distinct
        # policy code and response_received keep it apart from a schema error.
        assert reached(takeover_result)["ok"] is False, takeover_result
        assert takeover_result["code"] == "human_action_not_authorized", takeover_result
        assert takeover_result["retryable"] is False, takeover_result
        assert takeover_result["delivery"] == "response_received", takeover_result

        assert reached(fenced)["ok"] is True, fenced
        assert fenced["outcome"]["outcome"] == "fenced", fenced
        assert fenced["outcome"]["previous_fence_epoch"] == fence_epoch, fenced
        assert fenced["outcome"]["fence_epoch"] == fence_epoch + 1, fenced

        assert reached(released)["ok"] is True, released
        assert released["outcome"]["outcome"] == "released", released
        assert released["outcome"]["fence_epoch"] > fence_epoch + 1, released

        # The released session is really gone: the same claim/epoch cannot
        # dispatch again. This is runtime-state proof, not a reply check.
        assert reached(stale_result)["ok"] is False, stale_result
        assert stale_result["code"] in (
            "stale_fence",
            "stale_session",
            "stale_claim",
        ), stale_result
        assert stale_result["delivery"] == "response_received", stale_result


def main() -> None:
    check_example_shape()
    sdk_local_refusals()
    daemon_closed_dto()
    sdk_daemon_wire_refusal()
    sdk_route_walk()
    missing = sorted(set(DESKTOP_ROUTES) - SEEN_ROUTES)
    if missing:
        fail(f"the contract did not exercise desktop route(s): {missing}")
    print(
        "SDK desktop socket contract: PASS: all twelve desktop routes reached "
        "the live daemon authority runtime through the SDK's re-exported socket "
        "transport (success outcomes and authority refusals both at "
        "delivery=response_received); the daemon refused an unknown field, a "
        "wrong api_version and an oversized raw line on the wire and created no "
        "authority; unknown field, oversized body and wrong api_version were "
        "refused locally by the SDK before the wire (retryable=false, "
        "delivery=not_sent); heartbeat is asserted as a working authority "
        "renewal in the mock lane plus a response_received stale-epoch "
        "refusal, and human_takeover as the expected policy refusal; no real "
        "desktop session was observed"
    )


if __name__ == "__main__":
    main()
