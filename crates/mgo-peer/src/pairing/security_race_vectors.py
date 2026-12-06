#!/usr/bin/env python3
"""Deterministic mock security/race vector checker; no network or side effects."""
from pathlib import Path
import hashlib
import json
import sys

VECTORS = Path(__file__).with_name("security_race_vectors.json")
ROOT = Path(__file__).resolve().parents[4]
SOURCE_TESTS = {
    "replay_rejected": ("crates/mgo-peer/src/pairing/mod.rs", "nonce_is_one_time_even_after_bad_proof"),
    "spoof_rejected": ("crates/mgo-peer/src/pairing/mod.rs", "spoof_rejected_and_attempt_consumed"),
    "directional_least_privilege": ("crates/mgo-peer/src/pairing/mod.rs", "grants_are_directional_and_default_deny"),
    "revocation_before_dispatch": ("crates/mgo-peer/src/session/mod.rs", "revocation_fences_before_any_later_dispatch"),
    "reconnect_no_lease_restore": ("crates/mgo-peer/src/session/mod.rs", "reconnect_never_restores_lease_or_queue"),
    "no_queued_action_replay": ("crates/mgo-peer/src/session/mod.rs", "disconnect_discards_queued_actions_and_dispatch_cannot_replay"),
    "no_cross_peer_ledger": ("crates/mgo-peer/src/session/port.rs", "cross_peer_handle_is_rejected_before_authority_mapping"),
    "reconciliation_failure_preserves_session": ("crates/mgo-peer/src/session/port.rs", "reconciliation_authority_failure_preserves_the_valid_session"),
    "unsupported_transport_fail_closed": ("crates/mgo-peer/src/transport/mod.rs", "unsupported_public_relay_and_cloud_fail_closed"),
    "default_deny_capabilities": ("crates/mgo-peer/src/host_endpoint/mod.rs", "capability_view_is_default_deny_and_filtered"),
    "human_handback_cleanup": ("crates/mgo-peer/src/session/mod.rs", "human_handback_requires_cleanup_and_reobservation"),
    "policy_parity": ("crates/mgo-peer/src/host_endpoint/mod.rs", "local_and_remote_sensitive_actions_share_policy_denial"),
    "four_way_audit": ("crates/mgo-peer/src/host_endpoint/mod.rs", "audit_has_four_way_attribution_without_action_content"),
}


def digest(value):
    return hashlib.sha256(json.dumps(value, sort_keys=True, separators=(",", ":")).encode()).hexdigest()


def main():
    vectors = json.loads(VECTORS.read_text(encoding="utf-8"))
    expected = {
        "replay_rejected": {"attempts": 2, "accepted": 1},
        "spoof_rejected": {"attempts": 1, "accepted": 0},
        "directional_least_privilege": {"input": True, "terminal": False, "clipboard": False},
        "revocation_before_dispatch": {"queued": 0, "dispatch": "stale_fence"},
        "reconnect_no_lease_restore": {"old_lease": "fenced", "queued_after_reconnect": 0},
        "no_queued_action_replay": {"old_operation": "discarded", "dispatch_count": 0},
        "no_cross_peer_ledger": {"ledger_reads": 0, "decision": "denied"},
        "unsupported_transport_fail_closed": {"accepted": 0},
        "default_deny_capabilities": {"observation": False, "input": False, "clipboard": False, "lifecycle": False, "file": False, "terminal": False, "sensitive": False},
        "human_handback_cleanup": {"post_fence_dispatch": 0, "handback": "awaiting_reobservation"},
        "policy_parity": {"local_sensitive": "denied", "remote_sensitive": "denied"},
        "four_way_audit": {"phone_actor": True, "phone_app": True, "computer": True, "human": None},
    }
    failures = []
    for name, result in expected.items():
        actual = vectors["cases"].get(name)
        if actual != result:
            failures.append(f"{name}: expected {result}, got {actual}")
    for name in expected:
        print(f"{name}: {digest(vectors['cases'][name])}")
    for name, (relative, test_name) in SOURCE_TESTS.items():
        path = ROOT / relative
        if not path.exists() or f"fn {test_name}(" not in path.read_text(encoding="utf-8"):
            failures.append(f"{name}: missing Rust source test {relative}:{test_name}")
    if failures:
        for failure in failures:
            print(f"FAIL: {failure}", file=sys.stderr)
        return 1
    print(f"PASS: {len(expected)} deterministic security/race vectors")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
