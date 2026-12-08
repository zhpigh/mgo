#!/usr/bin/env python3
"""Prove the external SDK's ``phone()`` path reaches the live daemon listener.

The daemon side of the eight closed phone routes is proven over a real loopback
socket by ``phone_api_contract.py``. This contract proves the *SDK* side: an
out-of-tree consumer builds against ``sdk/mgo-sdk`` and drives
``MgoSdk::phone`` (and the additive ``phone_with_api_version``) through the
SDK's re-exported ``TcpTransport`` to a real ``mgo-daemon --backend phone``
listener.

It proves two different things, and keeps them distinct:

* **On the wire.** All eight ``PhoneApiRoute`` values return the daemon's own
  authority outcome (``claim_opened``, ``ai_admission``, ``dispatched``,
  ``human_takeover``, ``emergency_fence``) or a daemon authority refusal
  (``human_action_not_authorized``), never a transport failure. A
  ``backend_disconnected`` or ``not_sent`` outcome is a failure here. The
  daemon's closed wire contract is also proven on what the SDK actually sends:
  a raw oversized line (bypassing the SDK) is refused by the daemon's byte
  bound, and a body the SDK's DTO accepts but the daemon's authority rejects
  comes back as ``invalid_request`` with ``delivery == response_received``.
* **Before the wire.** The SDK refuses an unknown field (closed-DTO decode), an
  oversized body (its own ``MAX_PHONE_API_REQUEST_BYTES`` check) and a wrong
  ``api_version`` locally, with ``retryable == false`` and
  ``delivery == not_sent``. These are pre-transport refusals, not daemon
  refusals; the contract proves no authority was created by opening the same
  session/claim pair afterwards on the same daemon.

The daemon runs the mock Android backend. No real device, ADB, credential,
account, message body, or external network service is used. The example is
built and run in a temporary directory outside the repository, exactly as
``sdk_contract.py`` does for the deterministic fake example.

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
from phone_api_contract import (
    UUID_ONE,
    PhoneDaemon,
    claim_request,
    fence_request,
    release_request,
    submit_ai_request,
    submit_human_request,
    takeover_request,
)

SDK = ROOT / "sdk/mgo-sdk"
EXAMPLE = ROOT / "sdk/example-phone-socket"


def fail(message: str) -> None:
    print(f"sdk phone socket contract: FAIL: {message}", file=sys.stderr)
    raise SystemExit(1)


def read(path: Path) -> str:
    try:
        return path.read_text(encoding="utf-8")
    except (OSError, UnicodeDecodeError) as error:
        fail(f"cannot read {path.relative_to(ROOT)}: {error}")


def wire_body(envelope: dict) -> dict:
    """The SDK phone body is the inner ``request`` object, not the envelope.

    The request builders in ``phone_api_contract.py`` return the daemon's
    ``{"api_version", "op", "request"}`` envelope because that script speaks the
    raw wire. The SDK builds that envelope itself, so it takes the inner object.
    """
    return envelope["request"]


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
        fail("the phone-socket example must declare its own empty [workspace] root")
    if 'mgo-sdk = { path = "../mgo-sdk" }' not in manifest:
        fail("the phone-socket example must depend on mgo-sdk by path")
    source = read(EXAMPLE / "src/main.rs")
    for forbidden in ("mgo_harness", "mgo_core", "mgo_protocol"):
        if forbidden in source:
            fail(f"the phone-socket example reaches past the SDK into {forbidden}")
    if "mgo_sdk" not in source:
        fail("the phone-socket example does not use the SDK")


def run_driver(daemon: PhoneDaemon, calls: list[dict]) -> list[dict]:
    """Build and run the out-of-tree driver against the live daemon socket."""
    with tempfile.TemporaryDirectory(prefix="mgo-sdk-phone-socket-") as temporary:
        crate = Path(temporary)
        (crate / "src").mkdir()
        (crate / "Cargo.toml").write_text(
            "\n".join(
                (
                    "[package]",
                    'name = "mgo-sdk-phone-socket-contract"',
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

        environment = dict(os.environ)
        environment["MGO_PHONE_API_ADDR"] = f"127.0.0.1:{daemon.port}"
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
            fail(f"the out-of-tree SDK phone driver exited {result.returncode}")

        lines = [line for line in result.stdout.splitlines() if line.strip()]
        if not lines or lines[-1] != "SDK_PHONE_SOCKET_OK":
            print(result.stdout, file=sys.stderr)
            print(result.stderr, file=sys.stderr)
            fail("the out-of-tree SDK phone driver did not report SDK_PHONE_SOCKET_OK")
        try:
            parsed = json.loads(lines[0])
        except json.JSONDecodeError as error:
            fail(f"the driver output was not JSON: {error}")
        if not isinstance(parsed, list) or len(parsed) != len(calls):
            fail(f"the driver returned {parsed!r} for {len(calls)} calls")
        return parsed


def sdk_local_refusals() -> None:
    """Pre-transport refusals: the SDK refuses these before any bytes are sent.

    Unknown fields fail the SDK's closed-DTO decode, an oversized body fails
    the SDK's own byte bound, and a wrong ``api_version`` fails its version
    check. All three therefore report ``delivery == not_sent``. The
    ``after_refusals`` claim proves the daemon's authority was untouched.
    """
    oversized = wire_body(claim_request("session-oversized", "claim-oversized"))
    oversized["actor_id"] = "x" * 70_000
    if len(json.dumps(oversized)) <= 65_536:
        fail("the oversized fixture is not actually over the SDK's byte limit")

    with PhoneDaemon() as daemon:
        results = run_driver(
            daemon,
            [
                call("unknown_field", "recover", {"unexpected": True}),
                call("oversized_body", "claim_open", oversized),
                call("wrong_version", "recover", {}, api_version="3"),
                # None of the refusals reached the daemon: this exact pair opens.
                call(
                    "after_refusals",
                    "claim_open",
                    wire_body(claim_request("session-refusal", "claim-refusal")),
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
        assert after["outcome"]["outcome"] == "claim_opened", after


def daemon_wire_refusal() -> None:
    """On-the-wire refusals: the daemon refuses what actually reaches it.

    The SDK's byte bound and the daemon's byte bound are the same constant, so
    an oversized body cannot reach the daemon through the SDK. Prove the
    daemon's bound separately with a raw socket write that bypasses the SDK.

    Then prove the daemon enforces its closed contract on a body the SDK does
    send: ``session_generation == 0`` is valid for the SDK's closed DTO, so the
    SDK serializes and sends it, and the daemon's authority rejects it. The
    SDK reports ``delivery == response_received``, which distinguishes this
    from a pre-transport ``not_sent`` refusal.
    """
    with PhoneDaemon() as daemon:
        # Raw socket, no SDK: the daemon's own line-length bound refuses it.
        oversized_line = "x" * (65_536 + 1)
        assert daemon.rpc(oversized_line)["error"]["code"] == "invalid_request"

        invalid = wire_body(claim_request("session-wire", "claim-wire"))
        invalid["session_generation"] = 0
        [refused] = run_driver(daemon, [call("wire_invalid", "claim_open", invalid)])
        assert refused["ok"] is False, refused
        assert refused["code"] == "invalid_request", refused
        assert refused["retryable"] is False, refused
        # The daemon answered: this refusal happened on the wire.
        assert refused["delivery"] == "response_received", refused

        # The refused surfaces created no authority.
        [after] = run_driver(
            daemon,
            [
                call(
                    "after_wire",
                    "claim_open",
                    wire_body(claim_request("session-after-wire", "claim-after-wire")),
                )
            ],
        )
        assert after["ok"] is True, after
        assert after["outcome"]["outcome"] == "claim_opened", after


def sdk_route_walk() -> None:
    """All eight routes, in the order the daemon authority requires."""
    with PhoneDaemon() as daemon:
        recovered, claimed = run_driver(
            daemon,
            [
                call("recover", "recover", {}),
                call(
                    "claim_open",
                    "claim_open",
                    wire_body(claim_request("session-sdk", "claim-sdk")),
                ),
            ],
        )
        assert recovered["ok"] is True, recovered
        assert recovered["outcome"]["outcome"] == "recovered", recovered
        assert claimed["ok"] is True, claimed
        assert claimed["outcome"]["outcome"] == "claim_opened", claimed
        session = claimed["outcome"]["session"]
        assert session["device_id"] == "android-mock-1", session

        # The driver is a separate `cargo run`, so the request bodies below are
        # built before it starts. The phone_api_contract builders use tight
        # wall-clock windows because that script sends immediately; widen them
        # to the daemon's own limits so the contract is not timing-dependent.
        now = int(time.time() * 1000)
        submit_ai = wire_body(submit_ai_request(session))
        submit_ai["deadline"]["millis"] = now + 9_500
        submit_ai["timeout_ms"] = 10_000
        takeover = wire_body(takeover_request(session))
        takeover["credential"]["issued_at_ms"] = now - 120_000
        takeover["credential"]["expires_at_ms"] = now + 120_000

        admitted, dispatched, takeover_result, submitted, released, fenced = run_driver(
            daemon,
            [
                call(
                    "submit_ai",
                    "submit_ai",
                    submit_ai,
                    request_id="request-1",
                    correlation_id="correlation-1",
                ),
                call("dispatch_next", "dispatch_next", {}),
                call("human_takeover", "human_takeover", takeover),
                call("submit_human", "submit_human", wire_body(submit_human_request(session))),
                call("release_human_grant", "release_human_grant", wire_body(release_request())),
                call("emergency_fence", "emergency_fence", wire_body(fence_request(session))),
            ],
        )

        assert admitted["ok"] is True, admitted
        assert admitted["outcome"]["outcome"] == "ai_admission", admitted
        assert admitted["outcome"]["admission"]["admission"] == "admitted", admitted

        assert dispatched["ok"] is True, dispatched
        assert dispatched["outcome"]["outcome"] == "dispatched", dispatched
        result = dispatched["outcome"]["result"]
        assert result["state"] == "completed", result
        assert result["was_dispatched"] is True, result
        assert result["operation_id"] == UUID_ONE, result

        assert takeover_result["ok"] is True, takeover_result
        assert takeover_result["outcome"]["outcome"] == "human_takeover", takeover_result
        decision = takeover_result["outcome"]["decision"]
        # Served route, daemon authority refusal: no human credential provider
        # exists in Phase 1. This is a decision, not a transport failure.
        assert decision["decision"] == "rejected", decision
        assert decision["error"] == "broker_unavailable", decision

        for refused in (submitted, released):
            assert refused["ok"] is False, refused
            assert refused["code"] == "human_action_not_authorized", refused
            assert refused["retryable"] is False, refused
            # The daemon answered; this is not a NotSent transport failure.
            assert refused["delivery"] == "response_received", refused

        assert fenced["ok"] is True, fenced
        assert fenced["outcome"]["outcome"] == "emergency_fence", fenced
        decision = fenced["outcome"]["decision"]
        assert decision["decision"] == "fenced", decision
        assert decision["journaled"] is True, decision


def main() -> None:
    check_example_shape()
    sdk_local_refusals()
    daemon_wire_refusal()
    sdk_route_walk()
    print(
        "SDK phone socket contract: PASS: all eight phone routes reached the "
        "live daemon authority runtime through the SDK's re-exported socket "
        "transport; the daemon refused an oversized raw line and a DTO-valid "
        "but authority-invalid request the SDK sent (delivery=response_received); "
        "unknown field, oversized body and wrong api_version were refused "
        "locally before the wire (retryable=false, delivery=not_sent)"
    )


if __name__ == "__main__":
    main()
