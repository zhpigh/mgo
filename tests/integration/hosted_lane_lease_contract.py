#!/usr/bin/env python3
"""Prove the hosted phone lane keeps its claim alive past the lease window.

This contract is the repository-resident form of the reproduction that was
run against the hosted lane by hand. It launches the real
``mgo-daemon --backend phone`` binary on a free loopback port and drives it
over a real socket, so the lane's own behaviour is what is proven.

The hosted lane's claim lease is issued for 15 s with a 13 s dispatch-safe
window (``ClaimAuthorityConfig::default``: ``expiry_ms = 15_000``,
``safety_margin_ms = 2_000``). Without a renewal the session dies at second
13 and the lane is wedged:

* every later ``submit_ai`` is refused (``ownership_uncertain`` at the 13 s
  dispatch-safe point, then ``stale_claim``);
* the lane can no longer be recovered, because ``recover`` is refused
  ``invalid_lease`` while the adapter still holds the session's binding;
* no further claim can be opened, because the expired claim is left in the
  uncertain state and a new claim is refused ``device_claimed``.

With the renewal the lane keeps the *same* lease: AI work stays admitted past
the original window, the takeover route still reaches credential verification,
and the claim stays exclusive to the session that holds it.

No real device, ADB binary, credential, account, message body, or network
service is used. The daemon's effect path is the compiled
``AndroidInputAdapter`` over the in-process mock transport.
"""
import sys

sys.dont_write_bytecode = True

import contextlib
import subprocess
import time

from harness import DAEMON, ROOT, free_port, require_binary, rpc, wait_tcp

DEVICE = "android-mock-1"
UUID_ONE = "11111111-1111-1111-1111-111111111111"

# The hosted lane's lease budget, as the contract declares it.
EXPIRY_MS = 15_000
DISPATCH_SAFE_MS = 13_000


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


def claim_request(session_id: str = "session-1", claim_id: str = "claim-1", fence: int = 1) -> dict:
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
            "fence_epoch": fence,
            "session_generation": 1,
            "capability_revision": 1,
            "backend_exclusivity": {
                "evidence_id": "evidence-1",
                "kind": "mock_contract",
                "source": "hosted-lane-lease-renewal",
                "source_version": "1",
                "observed_at_ms": 1,
                "hash": "0" * 64,
                "interpretation": "deterministic hosted-lane evidence",
            },
        },
    }


def submit_ai_request(session: dict, key: str) -> dict:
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
            "deadline": {"clock_id": "phone-daemon-boot-1", "millis": epoch_ms() + 3000},
            "timeout_ms": 5000,
            "idempotency_key": key,
            "request_id": "request-1",
            "correlation_id": "correlation-1",
            "cancellation_token": None,
        },
    }


def takeover_request(session: dict) -> dict:
    """One takeover body bound to ``session``.

    The hosted lane ships no human credential provider, so this credential is
    always refused. The refusal still proves the lease was valid, because the
    route validates the lease before it consumes the credential: a live lease
    is refused ``broker_unavailable`` and a dead lease ``stale_claim``.
    """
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
                    "attestation": "synthetic",
                },
            },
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


def error_code(reply: dict) -> str:
    return (reply.get("error") or {}).get("code", "")


def outcome_tag(reply: dict) -> str:
    assert "error" not in reply, reply
    return reply["outcome"]["outcome"]


def the_lane_keeps_its_claim_alive_past_the_lease_window() -> None:
    """AI work stays admitted at the 13 s, 15 s and 20 s marks."""
    with PhoneDaemon() as daemon:
        opened = daemon.rpc(claim_request())
        assert outcome_tag(opened) == "claim_opened", opened
        session = opened["outcome"]["session"]

        for label, wait in (
            ("at the 13 s dispatch-safe point", DISPATCH_SAFE_MS),
            ("at the 15 s lease expiry", EXPIRY_MS),
            ("past the original lease window", EXPIRY_MS + 5000),
        ):
            time.sleep(wait / 1000)
            reply = daemon.rpc(submit_ai_request(session, f"key-{wait}"))
            assert error_code(reply) == "", f"submit_ai refused {label}: {reply}"
            assert outcome_tag(reply) == "ai_admission", f"submit_ai {label}: {reply}"


def the_lane_still_reaches_credential_verification_past_the_lease_window() -> None:
    """The takeover route still gets past the lease check."""
    with PhoneDaemon() as daemon:
        opened = daemon.rpc(claim_request())
        session = opened["outcome"]["session"]

        before = daemon.rpc(takeover_request(session))
        assert (
            before["outcome"]["decision"]["error"] == "broker_unavailable"
        ), before

        time.sleep((EXPIRY_MS + 5000) / 1000)

        after = daemon.rpc(takeover_request(session))
        assert (
            after["outcome"]["decision"]["error"] == "broker_unavailable"
        ), f"the lane's lease died: {after}"


def the_lane_stays_exclusive_to_the_session_that_holds_the_claim() -> None:
    """The renewal never widens the claim to cover another session."""
    with PhoneDaemon() as daemon:
        opened = daemon.rpc(claim_request())
        assert outcome_tag(opened) == "claim_opened", opened

        time.sleep((EXPIRY_MS + 5000) / 1000)

        foreign = daemon.rpc(claim_request("session-2", "claim-2", 2))
        assert error_code(foreign) == "device_claimed", foreign


def a_lane_without_a_claim_can_recover_and_claim_again() -> None:
    """Recovery clears the old authority and leaves the lane reusable."""
    with PhoneDaemon() as daemon:
        recovered = daemon.rpc({"api_version": "2", "op": "recover", "request": {}})
        assert outcome_tag(recovered) == "recovered", recovered

        fresh = daemon.rpc(claim_request())
        assert outcome_tag(fresh) == "claim_opened", fresh


def main() -> int:
    the_lane_keeps_its_claim_alive_past_the_lease_window()
    the_lane_still_reaches_credential_verification_past_the_lease_window()
    the_lane_stays_exclusive_to_the_session_that_holds_the_claim()
    a_lane_without_a_claim_can_recover_and_claim_again()
    print("hosted lane lease renewal: verified")
    return 0


if __name__ == "__main__":
    with contextlib.suppress(KeyboardInterrupt):
        sys.exit(main())
