#!/usr/bin/env python3
"""Lightweight, standard-library checks for the WP1 Phase 1 wire/domain vectors.

This checker intentionally does not build Rust or contact a device. It validates
canonical bytes/hash, closed taxonomy examples, exhaustive result/retry tables,
authority-transfer invariants, Harness-neutral interface parity, and the
deterministic mock conformance scenarios consumed by the focused Rust tests.
"""

from __future__ import annotations

import hashlib
import json
import sys
from pathlib import Path
from typing import Any

SCHEMA = "mgo.phase1.test-vector.v1"
CANONICALIZATION = "mgo-action-canonical-json-v1"
ACTION_SCHEMA = "mgo.action.v1"

STATES = [
    "accepted", "queued", "dispatched", "completed", "failed", "cancel_requested",
    "cancelled_before_dispatch", "cancelled_by_backend", "timed_out_before_dispatch",
    "fenced", "outcome_unknown",
]
OUTCOMES = ["pending", "completed", "failed_no_effect", "partial_effect", "not_dispatched", "unknown"]
DISPATCH = [False, True, None]
EFFECTS = ["not_requested", "pending", "confirmed", "not_observed", "contradicted", "unknown", "unsupported"]
DELIVERIES = ["not_delivered", "delivery_uncertain", "delivered_unverified", "delivered_verified", "unknown"]
KEY_MODES = ["same_key_same_payload", "same_key_different_payload", "new_key"]
STAGES = ["before_transfer", "during_transfer", "after_transfer"]
DESTINATION_STATES = ["import_incomplete", "active", "ready"]
DIRECTIONS = ["local_desktop", "connected_phone", "local_phone", "connected_computer"]
INTERFACES = ["mcp", "cli", "skill", "custom_script", "sdk_api"]

VALID_RESULTS = {
    ("accepted", "pending", False),
    ("queued", "pending", False),
    ("dispatched", "pending", True),
    ("completed", "completed", True),
    ("failed", "failed_no_effect", False),
    ("failed", "failed_no_effect", True),
    ("failed", "partial_effect", True),
    ("failed", "unknown", None),
    ("failed", "unknown", True),
    ("cancel_requested", "pending", False),
    ("cancel_requested", "pending", True),
    ("cancelled_before_dispatch", "not_dispatched", False),
    ("cancelled_by_backend", "failed_no_effect", True),
    ("cancelled_by_backend", "partial_effect", True),
    ("cancelled_by_backend", "completed", True),
    ("cancelled_by_backend", "unknown", True),
    ("timed_out_before_dispatch", "not_dispatched", False),
    ("fenced", "not_dispatched", False),
    ("outcome_unknown", "unknown", None),
    ("outcome_unknown", "unknown", True),
}

RECOVERY = {
    "requested": "resume_source_seal",
    "source_sealed": "reconcile_and_export",
    "reconciled": "reconcile_and_export",
    "exported": "resume_complete_export",
    "staged": "resume_staging_same_manifest",
    "commit_authorized": "resolve_activation_commit",
    "active": "revalidate_destination_before_ready",
    "ready": "destination_authority",
    "completed": "destination_authority",
    "aborted": "resume_source_only_with_proof_no_activation",
}

TERMINAL_STATES = {
    "completed", "failed", "cancelled_before_dispatch", "cancelled_by_backend",
    "timed_out_before_dispatch", "fenced", "outcome_unknown",
}


def delivery_valid(delivery: str, dispatched: bool | None) -> bool:
    if delivery == "not_delivered":
        return dispatched is False
    if delivery in {"delivered_unverified", "delivered_verified"}:
        return dispatched is True
    return delivery in {"delivery_uncertain", "unknown"}


def target_result_valid(result: dict[str, Any]) -> bool:
    state = result["state"]
    outcome = result["outcome"]
    dispatched = result["was_dispatched"]
    effect = result["effect_confirmation"]
    delivery = result["delivery_disposition"]
    evidence = result["evidence"]
    accepted_at = result["accepted_at"]
    dispatched_at = result["dispatched_at"]
    finished_at = result["finished_at"]
    reconciled_at = result["reconciled_at"]
    if result["schema_version"] != {"major": 1, "minor": 0}:
        return False
    if (state, outcome, dispatched) not in VALID_RESULTS:
        return False
    if (state in TERMINAL_STATES) != (finished_at is not None):
        return False
    if (state == "outcome_unknown") != (reconciled_at is not None):
        return False
    for earlier, later in (
        (accepted_at, reconciled_at),
        (finished_at, reconciled_at),
        (accepted_at, finished_at),
        (accepted_at, dispatched_at),
        (dispatched_at, finished_at),
    ):
        if earlier is not None and later is not None and later < earlier:
            return False
    if dispatched is True and dispatched_at is None:
        return False
    if dispatched_at is not None and dispatched is not True:
        return False
    if state == "dispatched" and (dispatched is not True or dispatched_at is None):
        return False
    if not delivery_valid(delivery, dispatched):
        return False
    if effect in {"confirmed", "not_observed", "contradicted"} and evidence is None:
        return False
    return (effect == "confirmed") == (delivery == "delivered_verified")


def load(vector_dir: Path, name: str) -> dict[str, Any]:
    with (vector_dir / name).open("r", encoding="utf-8") as handle:
        value = json.load(handle)
    assert value.get("schema") == SCHEMA, f"{name}: wrong vector schema"
    assert isinstance(value.get("scenario"), str) and value["scenario"], f"{name}: missing scenario"
    return value


def compact_json(value: Any) -> str:
    return json.dumps(value, ensure_ascii=False, sort_keys=True, separators=(",", ":"))


def check_canonical(vector: dict[str, Any]) -> None:
    envelope = vector["envelope"]
    scope = envelope["authority_scope"]
    canonical = {
        "schema": ACTION_SCHEMA,
        "canonicalization": CANONICALIZATION,
        "device_id": envelope["device_id"],
        "target_lineage_id": scope["target_lineage_id"],
        "target_id": envelope["target_id"],
        "target_kind": scope["target_kind"],
        "deployment_mode": scope["deployment_mode"],
        "control_direction": scope["control_direction"],
        "app_id": scope["app_id"],
        "surface_id": envelope["surface_id"],
        "actor_id": envelope["actor"]["actor_id"],
        "action": envelope["action"],
        "preconditions": envelope["preconditions"],
        "wait_predicate": envelope["wait_predicate"],
        "postconditions": envelope["postconditions"],
        "held_inputs": envelope["held_inputs"],
        "timeout_ms": envelope["timeout_ms"],
        "idempotency_key": envelope["idempotency_key"],
    }
    expected_bytes = vector["canonical_json"].encode("utf-8")
    assert compact_json(canonical).encode("utf-8") == expected_bytes, "canonical JSON bytes differ"
    assert hashlib.sha256(expected_bytes).hexdigest() == vector["sha256"], "canonical SHA-256 differs"
    assert len(vector["sha256"]) == 64 and vector["sha256"] == vector["sha256"].lower()
    assert envelope["deadline"]["millis"] > 0 and envelope["timeout_ms"] > 0
    assert isinstance(envelope["preconditions"], list)
    assert isinstance(envelope["postconditions"], list)
    assert isinstance(envelope["held_inputs"], list)


def check_results(vector: dict[str, Any]) -> None:
    valid = vector["unknown_outcome"]
    assert valid["state"] == "outcome_unknown"
    assert valid["outcome"] == "unknown"
    assert valid["was_dispatched"] is None
    invalid = vector["invalid_dispatched_fenced"]
    assert invalid["state"] == "fenced"
    assert invalid["outcome"] == "not_dispatched"
    assert invalid["was_dispatched"] is True


def check_result_matrix(vector: dict[str, Any]) -> None:
    dimensions = vector["historical_dimensions"]
    assert dimensions == {"states": STATES, "outcomes": OUTCOMES, "was_dispatched_values": DISPATCH}
    rows = vector["historical_rows"]
    assert len(rows) == 198
    seen: set[tuple[str, str, bool | None]] = set()
    for row in rows:
        triple = (row["state"], row["outcome"], row["was_dispatched"])
        assert triple[0] in STATES and triple[1] in OUTCOMES and triple[2] in DISPATCH
        assert triple not in seen, f"duplicate historical row: {triple}"
        seen.add(triple)
        assert row["valid"] is (triple in VALID_RESULTS), f"wrong historical validity: {triple}"
    expected = {(state, outcome, dispatched) for state in STATES for outcome in OUTCOMES for dispatched in DISPATCH}
    assert seen == expected
    assert sum(row["valid"] for row in rows) == 20
    assert vector["historical_counts"] == {"total": 198, "valid": 20, "invalid": 178}

    delta = vector["compatibility_delta"]
    assert delta["historical_table_preserved"] is True
    assert delta["effect_confirmation_values"] == EFFECTS
    assert delta["delivery_disposition_values"] == DELIVERIES
    effect_seen: set[tuple[str, str, bool]] = set()
    for row in delta["rows"]:
        key = (row["effect_confirmation"], row["delivery_disposition"], row["observation_evidence_present"])
        assert key[0] in EFFECTS and key[1] in DELIVERIES and isinstance(key[2], bool)
        assert key not in effect_seen, f"duplicate effect/delivery row: {key}"
        effect_seen.add(key)
        effect, delivery, evidence = key
        assert row["state"] == "completed" and row["outcome"] == "completed"
        assert row["was_dispatched"] is True  # effect-matrix anchor
        requires_evidence = effect in {"confirmed", "not_observed", "contradicted"}
        expected_valid = delivery_valid(delivery, True) and (not requires_evidence or evidence) and (
            (effect == "confirmed") == (delivery == "delivered_verified")
        )
        assert row["valid"] is expected_valid, f"wrong effect/delivery validity: {key}"
    assert effect_seen == {(effect, delivery, evidence) for effect in EFFECTS for delivery in DELIVERIES for evidence in (False, True)}
    assert len(effect_seen) == 70

    independence = vector["adapter_dispatch_and_backend_delivery_are_independent"]
    assert independence["rule"] == (
        "delivery_uncertain_accepts_proven_adapter_dispatch_and_uncertain_backend_delivery"
    )
    delivery_seen: set[tuple[str, str, bool | None, str]] = set()
    for row in independence["rows"]:
        key = (row["state"], row["outcome"], row["was_dispatched"], row["delivery_disposition"])
        assert key not in delivery_seen, f"duplicate dispatch/delivery row: {key}"
        delivery_seen.add(key)
        expected_valid = delivery_valid(key[3], key[2])
        assert row["valid"] is expected_valid, f"wrong dispatch/delivery validity: {key}"
    assert delivery_seen == {
        (state, outcome, dispatched, delivery)
        for state, outcome, dispatched in VALID_RESULTS
        for delivery in DELIVERIES
    }


def check_target_result_semantics(vector: dict[str, Any]) -> None:
    required_fields = {
        "schema_version", "authority_scope", "session_id", "claim_id", "claim_epoch",
        "fence_epoch", "actor_id", "operation_id", "state", "outcome", "was_dispatched",
        "effect_confirmation", "delivery_disposition", "lease_invalidated", "error",
        "evidence", "accepted_at", "dispatched_at", "finished_at", "reconciled_at",
    }
    assert vector["required_fields"] == sorted(required_fields)
    assert "lease_invalidated" in required_fields
    assert vector["observation_evidence_required_for"] == ["confirmed", "not_observed", "contradicted"]
    assert vector["confirmed_iff_delivered_verified"] is True
    assert vector["lease_invalidated_is_independent_and_required"] is True

    required_cases = {
        "valid_without_phone_device_id",
        "valid_independent_lease_invalidation",
        "valid_accepted_without_fabricated_times",
        "unevidenced_confirmed",
        "unevidenced_not_observed",
        "unevidenced_contradicted",
        "evidenced_confirmed",
        "contradictory_confirmed_delivery",
        "contradictory_verified_effect",
        "true_dispatch_requires_time",
        "dispatch_before_acceptance",
        "finish_before_dispatch",
        "terminal_requires_finish",
        "nonterminal_rejects_finish",
        "unknown_requires_reconciliation",
        "valid_unknown_preserves_actual_reconciliation_time",
        "reconciliation_before_finish",
        "adapter_dispatch_with_uncertain_backend_delivery",
    }
    cases = vector["cases"]
    assert {case["name"] for case in cases} == required_cases
    assert len(cases) == len(required_cases)
    for case in cases:
        result = case["result"]
        assert set(result) == required_fields, f"wrong target result fields: {case['name']}"
        assert isinstance(result["lease_invalidated"], bool)
        expected_valid = target_result_valid(result)
        assert case["expected_valid"] is expected_valid, f"wrong target result validity: {case['name']}"
        if case["name"] == "valid_without_phone_device_id":
            assert "device_id" not in result
            assert result["authority_scope"]["device_id"] is None
            assert result["authority_scope"]["target_id"] == "target-desktop"
        if case["name"] == "valid_unknown_preserves_actual_reconciliation_time":
            assert result["reconciled_at"] == result["finished_at"] == 20
            assert result["was_dispatched"] is None and result["dispatched_at"] is None

    missing_lease = vector["missing_lease_invalidated_result"]
    assert set(missing_lease) == required_fields - {"lease_invalidated"}
    assert "lease_invalidated" not in missing_lease


def expected_retry(delivery: str, key: str, stage: str, destination: str) -> tuple[str, str, bool, str | None]:
    owner = "destination" if stage == "after_transfer" else "source"
    error = None
    redispatch = False
    if stage == "during_transfer":
        disposition, error = "mutation_disabled_during_transfer", "ownership_uncertain"
    elif stage == "after_transfer" and destination == "import_incomplete":
        disposition, error = "transfer_incomplete", "transfer_incomplete"
    elif key == "same_key_different_payload":
        disposition, error = "idempotency_conflict", "idempotency_conflict"
    elif key == "same_key_same_payload":
        if delivery == "not_delivered":
            disposition = "return_retained"
        else:
            disposition = "observe_and_reconcile"
    elif stage == "after_transfer" and destination == "active":
        disposition, error = "mutation_disabled_during_transfer", "ownership_uncertain"
    elif delivery == "not_delivered":
        disposition, redispatch = "admit_new_operation", True
    else:
        disposition, error = "observe_and_reconcile", "outcome_unknown"
    return owner, disposition, redispatch, error


def check_retry_matrix(vector: dict[str, Any]) -> None:
    assert vector["dimensions"] == {
        "delivery_dispositions": DELIVERIES,
        "key_modes": KEY_MODES,
        "transfer_stages": STAGES,
        "destination_states": DESTINATION_STATES,
    }
    rows = vector["rows"]
    assert len(rows) == 135
    assert vector["counts"] == {"total": 135, "normative_ready_state": 15, "recovery": 120}
    assert vector["normative_ready_state_definition"] == "transfer_stage=after_transfer AND destination_state=ready"
    seen: set[tuple[str, str, str, str]] = set()
    for row in rows:
        key = (row["delivery_disposition"], row["key_mode"], row["transfer_stage"], row["destination_state"])
        assert key[0] in DELIVERIES and key[1] in KEY_MODES and key[2] in STAGES and key[3] in DESTINATION_STATES
        assert key not in seen, f"duplicate retry row: {key}"
        seen.add(key)
        expected = expected_retry(*key)
        actual = (row["authority_owner"], row["disposition"], row["redispatch_allowed"], row["error"])
        assert actual == expected, f"wrong retry decision: {key}: {actual} != {expected}"
        assert row["normative_ready_state"] is (key[2] == "after_transfer" and key[3] == "ready")
        if key[1].startswith("same_key"):
            assert row["redispatch_allowed"] is False
        if key[2] == "during_transfer":
            assert row["disposition"] == "mutation_disabled_during_transfer"
        if key[2] == "after_transfer" and key[3] == "import_incomplete":
            assert row["disposition"] == "transfer_incomplete"
            assert row["redispatch_allowed"] is False
        if key[2] == "after_transfer" and key[3] == "active" and key[1] == "new_key":
            assert row["disposition"] == "mutation_disabled_during_transfer"
    assert seen == {(delivery, key, stage, destination) for delivery in DELIVERIES for key in KEY_MODES for stage in STAGES for destination in DESTINATION_STATES}
    assert sum(row["normative_ready_state"] for row in rows) == 15


def check_frames(vector: dict[str, Any]) -> None:
    for drop in vector["valid_event"]["drops"]:
        assert drop["count"] > 0
        assert drop["last_sequence"] >= drop["first_sequence"]
        assert drop["last_sequence"] - drop["first_sequence"] + 1 == drop["count"]
    assert vector["zero_credit_request"]["params"]["grant"]["credits"] == 0


def check_tree(vector: dict[str, Any]) -> None:
    snapshot = vector["snapshot"]
    reference = vector["reference"]
    for field in ("device_id", "session_id", "tree_id", "revision"):
        assert reference[field] == snapshot[field], f"UI reference mismatch: {field}"
    assert reference["expires_at"] > 20
    assert reference["expires_at"] <= 100
    assert any(node["node_id"] == reference["node_id"] for node in snapshot["nodes"])
    invalidation = vector["invalidation"]
    assert invalidation["invalidated_revision"] == reference["revision"]
    assert invalidation["replacement_revision"] > invalidation["invalidated_revision"]


def version_tuple(value: dict[str, int]) -> tuple[int, int]:
    return value["major"], value["minor"]


def negotiate(case: dict[str, Any]) -> tuple[int, int] | None:
    client_version = version_tuple(case["client_version"])
    server_version = version_tuple(case["server_version"])
    client_window = case["client_window"]
    server_window = case["server_window"]
    client_min = version_tuple(client_window["min"])
    client_max = version_tuple(client_window["max"])
    server_min = version_tuple(server_window["min"])
    server_max = version_tuple(server_window["max"])
    if client_min[0] != client_max[0] or server_min[0] != server_max[0]:
        return None
    if client_min[0] != server_min[0]:
        return None
    if not (client_min <= client_version <= client_max):
        return None
    if not (server_min <= server_version <= server_max):
        return None
    low = max(client_min[1], server_min[1])
    high = min(client_max[1], server_max[1])
    if low > high:
        return None
    return client_version[0], high


def check_versions(vector: dict[str, Any]) -> None:
    request = vector["negotiate_request"]["params"]["request"]
    window = request["client_window"]
    assert version_tuple(window["min"]) <= version_tuple(request["client_version"]) <= version_tuple(window["max"])
    for case in vector["negotiation_cases"]:
        actual = negotiate(case)
        if "expected_error" in case:
            assert actual is None, f"{case['name']}: expected incompatibility"
        else:
            assert actual == version_tuple(case["expected"]), f"{case['name']}: wrong negotiated version"
    mismatch = vector["envelope_version_mismatch"]
    assert version_tuple(mismatch["negotiated_version"]) != version_tuple(mismatch["request_version"])


def check_stale(vector: dict[str, Any]) -> None:
    action = vector["valid_action"]
    assert vector["expected_errors"]["valid"] is None
    for name in ("stale_claim", "stale_session", "stale_fence"):
        patch = vector[f"{name}_patch"]
        assert any(action[field] != value for field, value in patch.items())
        assert vector["expected_errors"][name] == name
    assert vector["lease"]["key"]["fence_epoch"] == vector["session"]["fence_epoch"]
    assert vector["newer_session_fence_epoch"] > vector["lease"]["key"]["fence_epoch"]
    assert vector["expected_lease_error"] == "stale_fence"


def normalized_scope(scope: dict[str, Any]) -> dict[str, Any]:
    value = dict(scope)
    value["remote_session_generation"] = None
    return value


def check_idempotency(vector: dict[str, Any]) -> None:
    assert vector["ledger_key_fields"] == ["authority_scope", "target_id", "actor_id", "idempotency_key"]
    reservations = (
        vector["first_reservation"],
        vector["duplicate_reservation_after_generation_change"],
        vector["reconnect_reservation"],
        vector["conflicting_reservation_after_generation_change"],
    )
    keys = {
        (
            compact_json(normalized_scope(item["authority_scope"])),
            item["target_id"], item["actor_id"], item["idempotency_key"],
        )
        for item in reservations
    }
    assert len(keys) == 1
    first_scope = vector["first_scope"]["authority_scope"]
    successor_scope = vector["successor_scope"]["authority_scope"]
    reconnect_scope = vector["reconnect_scope"]["authority_scope"]
    assert first_scope["target_id"] == successor_scope["target_id"] == reconnect_scope["target_id"]
    assert first_scope["pairing_id"] == successor_scope["pairing_id"] == reconnect_scope["pairing_id"]
    assert first_scope["remote_session_generation"] < successor_scope["remote_session_generation"] < reconnect_scope["remote_session_generation"]
    assert vector["successor_scope"]["claim_epoch"] > vector["first_scope"]["claim_epoch"]
    assert vector["successor_scope"]["transport_generation"] > vector["first_scope"]["transport_generation"]
    assert reservations[0]["canonical_hash"] == reservations[1]["canonical_hash"] == reservations[2]["canonical_hash"]
    assert reservations[0]["canonical_hash"] != reservations[3]["canonical_hash"]
    assert vector["expected"]["duplicate_operation_id"] == reservations[0]["operation_id"]
    assert vector["expected"]["reconnect"] == "duplicate_in_progress"
    assert vector["expected"]["redispatch_allowed"] is False
    assert vector["proposed_minimum_retention_ms"] >= 86_400_000
    assert vector["retention_status"] == "proposal_pending_rescoped_contract_review"
    assert vector["sole_owner"] == "authority_selected_by_target_scope"


def authority_scope_valid(scope: dict[str, Any]) -> bool:
    direction = scope["control_direction"]
    expected_kind = {
        "local_desktop": "desktop_app", "connected_computer": "desktop_app",
        "connected_phone": "connected_phone", "local_phone": "phone_app_surface",
    }.get(direction)
    expected_mode = "desktop_installation" if direction in {"local_desktop", "connected_phone"} else "mobile_embedded"
    if scope["target_kind"] != expected_kind or scope["deployment_mode"] != expected_mode:
        return False
    identity = [scope["origin_peer_id"], scope["pairing_id"], scope["remote_principal_id"]]
    if not (all(value is not None for value in identity) or all(value is None for value in identity)):
        return False
    if scope["remote_session_generation"] is not None and not all(value is not None for value in identity):
        return False
    if scope["target_kind"] == "connected_phone":
        return scope["device_id"] is not None and scope["app_id"] is None and scope["surface_id"] is None
    if scope["target_kind"] == "desktop_app":
        return scope["device_id"] is None and scope["app_id"] is not None and scope["surface_id"] is None
    return scope["device_id"] is None and scope["app_id"] is not None and scope["surface_id"] is not None


def check_domain_matrix(vector: dict[str, Any]) -> None:
    assert vector["deployment_modes"] == ["desktop_installation", "mobile_embedded"]
    assert vector["control_directions"] == DIRECTIONS
    assert vector["device_id_rule"] == "stable_connected_phone_identity_only"
    seen = set()
    for case in vector["cases"]:
        scope = case["authority_scope"]
        assert case["name"] not in seen
        seen.add(case["name"])
        assert case["expected_authority_valid"] is authority_scope_valid(scope), case["name"]
        identity = [scope["origin_peer_id"], scope["pairing_id"], scope["remote_principal_id"]]
        original_valid = authority_scope_valid(scope) and (
            all(value is None for value in identity) or scope["remote_session_generation"] is not None
        )
        assert case["expected_original_scope_valid"] is original_valid, case["name"]
    for direction in DIRECTIONS:
        for remote in ("absent", "identity_only", "session"):
            assert f"{direction}_{remote}" in seen
    assert {case["authority_scope"]["deployment_mode"] for case in vector["cases"] if case["expected_authority_valid"]} == {"desktop_installation", "mobile_embedded"}


def check_transfer_matrix(vector: dict[str, Any]) -> None:
    orientations = {item["name"]: item for item in vector["orientations"]}
    assert set(orientations) == {"host_to_phone", "phone_to_host"}
    for name, orientation in orientations.items():
        source = orientation["source"]
        destination = orientation["destination"]
        assert authority_scope_valid(source["authority_scope"])
        assert authority_scope_valid(destination["authority_scope"])
        assert source["authority_scope"]["target_lineage_id"] == destination["authority_scope"]["target_lineage_id"] == orientation["target_lineage_id"]
        assert source["target_id"] == source["authority_scope"]["target_id"]
        assert destination["target_id"] == destination["authority_scope"]["target_id"]
        assert source["target_id"] != destination["target_id"]
        assert source["peer_id"] != destination["peer_id"]
        assert source["epoch"] > 0 and destination["epoch"] > 0
        expected_directions = ("connected_phone", "local_phone") if name == "host_to_phone" else ("local_phone", "connected_phone")
        actual_directions = (source["authority_scope"]["control_direction"], destination["authority_scope"]["control_direction"])
        assert actual_directions == expected_directions
        grant = orientation["transfer_grant"]
        assert grant["pairing_id"] == orientation["pairing_id"]
        assert grant["source_peer_id"] == source["peer_id"]
        assert grant["destination_peer_id"] == destination["peer_id"]
        assert grant["source_target_id"] == source["target_id"]
        assert grant["destination_target_id"] == destination["target_id"]
        assert grant["target_lineage_id"] == orientation["target_lineage_id"]
        assert grant["orientation"] == name
        host_scope = source["authority_scope"] if name == "host_to_phone" else destination["authority_scope"]
        assert host_scope["pairing_id"] == grant["pairing_id"]
        assert host_scope["remote_principal_id"] == grant["remote_principal_id"]
        assert host_scope["remote_session_generation"] > 0
        assert grant["issued_at"] < grant["expires_at"]
    assert all(vector["invariants"].values())

    phase_rows = vector["phase_rows"]
    assert len(phase_rows) == 20
    phase_seen = set()
    for row in phase_rows:
        key = (row["orientation"], row["phase"])
        assert key not in phase_seen
        phase_seen.add(key)
        phase = row["phase"]
        assert phase in RECOVERY
        assert row["ledger_owner"] == ("destination" if phase in {"active", "ready", "completed"} else "source")
        assert row["new_mutation_allowed"] is (phase in {"ready", "completed"})
        assert row["admitted_work_may_finish"] is (phase in {"requested", "ready", "completed"})
        assert row["recovery_action"] == RECOVERY[phase]
    assert phase_seen == {(name, phase) for name in orientations for phase in RECOVERY}

    boundaries = {
        "before_request", "after_request", "after_source_sealed", "after_reconciled",
        "after_exported", "after_staged", "after_commit_authorized", "before_activation",
        "after_activation_before_ack", "after_ack_before_ready", "after_ready_before_completed",
    }
    crash_rows = vector["crash_rows"]
    assert len(crash_rows) == 22
    assert {(row["orientation"], row["boundary"]) for row in crash_rows} == {(name, boundary) for name in orientations for boundary in boundaries}
    for row in crash_rows:
        ready = row["boundary"] == "after_ready_before_completed"
        assert row["resolved_phase"] in RECOVERY
        assert row["new_mutation_allowed"] is ready
        assert row["admitted_work_may_finish"] is (row["boundary"] in {"before_request", "after_request", "after_ready_before_completed"})
        assert row["redispatch_allowed"] is False and row["same_transfer_id_required"] is True
        if ready:
            assert row["resolved_phase"] == "ready"

    faults = {
        "truncated", "corrupt", "unauthenticated", "missing_record", "incorrect_record_count",
        "duplicate_record", "duplicate_durable_tuple", "conflicting_durable_tuple",
        "duplicate_alias", "conflicting_alias", "tampered_record_hash", "tampered_manifest_hash",
        "wrong_orientation", "wrong_pairing", "wrong_grant",
    }
    import_rows = vector["import_fault_rows"]
    assert len(import_rows) == 30
    assert {(row["orientation"], row["import_fault"]) for row in import_rows} == {(name, fault) for name in orientations for fault in faults}
    for row in import_rows:
        assert row["fail_closed"] is True
        assert row["new_mutation_allowed"] is False and row["retained_key_admission_allowed"] is False
        assert row["error"] == ("transfer_rejected" if row["import_fault"] == "unauthenticated" else "transfer_incomplete")

    scenarios = vector["scenario_rows"]
    assert len(scenarios) == 16
    for name in orientations:
        selected = [row for row in scenarios if row["orientation"] == name]
        assert len(selected) == 8
        assert all(row["redispatch_allowed"] is False for row in selected)
        by_name = {row["name"]: row for row in selected}
        assert by_name["same_key_unknown"]["expected"] == "observe_and_reconcile"
        assert by_name["same_key_not_delivered"]["expected"] == "return_retained"
        assert by_name["same_key_different_payload"]["expected"] == "idempotency_conflict"
        assert by_name["missing_alias"]["expected"] == "transfer_incomplete"
        assert by_name["corrupt_alias"]["expected"] == "transfer_incomplete"
        assert by_name["lost_activation_ack"]["source_dispatch_allowed"] is False
        assert by_name["lost_activation_ack"]["second_activation_commit_allowed"] is False
        assert by_name["source_restart_after_activation"]["source_dispatch_allowed"] is False
        assert by_name["destination_restart_before_ready"]["new_mutation_allowed"] is False


def check_human(vector: dict[str, Any]) -> None:
    credential = vector["credential"]
    assert 16 <= len(credential["nonce"]) <= 128
    assert 16 <= len(vector["second_attempt_nonce"]) <= 128
    assert credential["device_id"] == vector["expectation"]["device_id"]
    assert credential["device_id"] != vector["wrong_scope_expectation"]["device_id"]
    assert credential["scope"]["allowed_actions"]
    assert vector["expected"]["first"] == "accepted"
    assert vector["expected"]["replay"] == "replayed"
    assert vector["expected"]["wrong_scope"] == "wrong_scope"
    assert vector["audit_policy"]["credential_id_may_be_audited"] is True
    assert vector["audit_policy"]["proof_material_may_be_audited"] is False


def check_emergency(vector: dict[str, Any]) -> None:
    assert vector["expected_human_authority"] is False
    decision = vector["fenced_decision"]
    assert decision["fence_epoch"] > decision["previous_fence_epoch"]
    assert "credential" not in decision and "grant" not in decision
    expected = {case["name"]: case["expected"] for case in vector["audit_cases"]}
    assert expected["normal_mutation_without_main_sink_is_denied"] == "denied"
    assert expected["emergency_fence_may_use_reserved_journal"] == "fence_journal_only"
    assert expected["emergency_fence_with_full_journal_is_denied"] == "denied"


def check_privacy(vector: dict[str, Any]) -> None:
    summaries = json.dumps(vector["expected_summaries"], sort_keys=True)
    for forbidden in vector["forbidden_in_audit"]:
        assert forbidden not in summaries, f"privacy sentinel leaked into audit summary: {forbidden}"
    assert vector["expected_summaries"]["input_text"]["parameters"]["text"] == "redacted"
    assert vector["expected_summaries"]["press_key"]["parameters"]["key"] == "redacted"
    assert vector["expected_summaries"]["tap"]["parameters"] == {"x": "omitted", "y": "omitted"}
    assert vector["durable_logging_rule"] == "redact_before_append"


def check_interface_matrix(vector: dict[str, Any]) -> None:
    assert vector["interfaces"] == INTERFACES
    assert len(vector["harness_operations"]) == 35
    assert len(vector["peer_operations"]) == 21
    assert set(vector["peer_operations"]).issubset(vector["harness_operations"])
    assert "get_audit_summary" in vector["harness_operations"]
    assert vector["audit_summary"] == {"request": "get_audit_summary", "response": "audit_summary", "records_are_typed": True}
    assert vector["cancellation_audit"] == {"operation_id_required": True, "new_idempotency_key_required": False}
    assert set(vector["four_way_attribution_fields"]) == {
        "human_confirmation", "remote_principal_id", "phone_app_id", "paired_computer_peer_id",
    }
    assert len(vector["direction_d_lifecycle"]) == 6
    assert "revoke_pairing" in vector["human_confirmation_operations"]
    assert vector["filtering_grants_authority"] is False
    rows = vector["negotiation_rows"]
    assert len(rows) == 15
    for interface in INTERFACES:
        selected = [row for row in rows if row["interface"] == interface]
        assert len(selected) == 3
        negotiated = next(row for row in selected if row["expected_outcome"] == "negotiated")
        assert negotiated["expected_enabled"] == [operation for operation in vector["harness_operations"] if operation in negotiated["requested"] and operation in negotiated["policy_allowed"]]
        rejected = next(row for row in selected if row["expected_outcome"] == "rejected")
        assert rejected["expected_enabled"] == [] and rejected["expected_error"] == "permission_denied"
        incompatible = next(row for row in selected if row["expected_outcome"] == "incompatible")
        assert incompatible["server_major"] == 2 and incompatible["expected_error"] == "protocol_version_incompatible"

    capability = vector["capability_fixture"]
    rule = vector["visibility_rule"]
    for row in vector["capability_rows"]:
        visible = []
        for name, record in capability.items():
            if record["availability"] == "permission_denied":
                continue
            if any(permission not in rule["allowed_permissions"] for permission in record["permissions"]):
                continue
            if row["actor_class"] != "human_broker_verified" and any(permission in rule["human_only_permissions"] for permission in record["permissions"]):
                continue
            visible.append(name)
        assert sorted(visible) == row["expected_visible"]

    error_rows = vector["interface_error_rows"]
    assert len(error_rows) == 38
    assert len({row["error"] for row in error_rows}) == 38
    assert all(row["error"] == row["mapped_error"] for row in error_rows)
    assert {row["error"] for row in error_rows} == {
        "invalid_request", "unknown_device", "device_claimed", "ownership_uncertain", "stale_claim",
        "stale_session", "stale_fence", "invalid_lease", "lease_expired", "actor_mismatch",
        "human_credential_invalid", "human_credential_replayed", "human_credential_wrong_scope",
        "human_action_not_authorized", "broker_unavailable", "idempotency_conflict",
        "idempotency_unavailable", "ledger_unavailable", "ledger_corrupt", "audit_unavailable",
        "fence_journal_unavailable", "stale_reference", "tree_invalidated", "unsupported_capability",
        "capability_unavailable", "permission_denied", "deadline_exceeded", "cancellation_unsupported",
        "protocol_version_incompatible", "protocol_version_mismatch", "backend_error",
        "backend_disconnected", "backend_timeout", "outcome_unknown", "transfer_incomplete",
        "transfer_rejected", "authority_transferred", "internal_error",
    }
    peer_rows = vector["peer_error_rows"]
    assert len(peer_rows) == 12 and len({row["error"] for row in peer_rows}) == 12
    assert all(row["mapped_error"] for row in peer_rows)
    assert next(row for row in peer_rows if row["error"] == "unauthenticated")["mapped_error"] == "permission_denied"
    assert next(row for row in peer_rows if row["error"] == "version_mismatch")["mapped_error"] == "protocol_version_mismatch"
    assert next(row for row in peer_rows if row["error"] == "authority_unavailable")["mapped_error"] == "ledger_unavailable"

    lifecycle = {row["name"]: row for row in vector["peer_lifecycle_rows"]}
    assert lifecycle["pair_authenticated"]["accepted"] is True
    assert lifecycle["authenticate_authenticated"]["accepted"] is True
    assert lifecycle["pairing_revoked"]["dispatch_allowed"] is False
    assert lifecycle["pairing_expired"]["dispatch_allowed"] is False
    assert lifecycle["reconnect_generation_2"]["remote_session_generation"] > lifecycle["reconnect_generation_1"]["remote_session_generation"]
    assert lifecycle["reconnect_generation_2"]["prior_generation_fenced"] is True
    assert lifecycle["stale_remote_session"]["dispatch_allowed"] is False
    assert lifecycle["caller_actor_assertion"]["authoritative"] is False
    assert lifecycle["caller_actor_assertion"]["dispatch_allowed"] is False
    assert vector["secret_proof_debug"] == "[redacted]"


def check_discovery_audit_matrix(vector: dict[str, Any]) -> None:
    assert vector["request_operations"] == ["discover_targets", "get_audit_summary"]
    assert vector["response_operations"] == ["targets", "audit_summary"]
    rows = vector["rows"]
    assert len(rows) == 21
    for row in rows:
        if row["kind"] == "request_limit":
            assert row["valid"] is (1 <= row["limit"] <= 100)
        elif row["kind"] == "response_count":
            assert row["valid"] is (row["count"] <= 100)
        else:
            assert row["valid"] is False
    for operation in vector["request_operations"]:
        selected = [row for row in rows if row["operation"] == operation]
        assert {row["limit"] for row in selected if row["kind"] == "request_limit"} == {0, 1, 100, 101}
        assert {row["count"] for row in selected if row["kind"] == "response_count"} == {0, 1, 100, 101}


def check_boundary_matrix(vector: dict[str, Any]) -> None:
    limits = vector["limits"]
    assert limits == {
        "request_bytes": 1_048_576, "text_bytes": 16_384, "proof_bytes": 65_536,
        "evidence_bytes": 16_384, "collection_items": 1_024, "transfer_records": 4_096,
        "capability_records": 256, "observation_nodes": 4_096,
    }
    for row in vector["request_rows"]:
        assert row["valid"] is (1 <= row["size"] <= limits["request_bytes"])
    for row in vector["text_rows"]:
        assert row["valid"] is (1 <= row["size"] <= limits["text_bytes"])
    for row in vector["proof_rows"]:
        assert row["valid"] is (1 <= row["size"] <= limits["proof_bytes"])
    for row in vector["collection_rows"]:
        key = row["boundary"]
        maximum = limits[key if key != "collection" else "collection_items"]
        assert row["valid"] is (row["count"] <= maximum)
    duplicate_rows = vector["duplicate_known_field_rows"]
    assert len(duplicate_rows) == 6
    assert {row["boundary"] for row in duplicate_rows} == {
        "envelope", "payload", "request", "actor", "action", "transfer_record",
    }
    for row in duplicate_rows:
        assert row["valid"] is False and row["reason"] == "duplicate_known_field"
        assert row["field"] in json.loads(row["valid_json"])
        assert json.loads(row["json"]) == json.loads(row["valid_json"])


def check_manifest(vector_dir: Path) -> None:
    manifest_path = vector_dir / "manifest.json"
    if not manifest_path.exists():
        return
    with manifest_path.open("r", encoding="utf-8") as handle:
        manifest = json.load(handle)
    assert manifest["schema"] == SCHEMA
    entries = manifest["vectors"]
    names = [entry["file"] for entry in entries]
    expected = sorted(path.name for path in vector_dir.glob("*.json") if path.name != "manifest.json")
    assert names == expected, "manifest must list every vector exactly once in sorted order"
    for entry in entries:
        path = vector_dir / entry["file"]
        digest = hashlib.sha256(path.read_bytes()).hexdigest()
        assert digest == entry["sha256"], f"manifest hash mismatch: {entry['file']}"


def main() -> int:
    vector_dir = Path(sys.argv[1]) if len(sys.argv) > 1 else Path(__file__).resolve().parent
    vectors = {
        "canonical-action.json": check_canonical,
        "result-taxonomy.json": check_results,
        "operation-result-matrix.json": check_result_matrix,
        "target-result-semantics.json": check_target_result_semantics,
        "delivery-retry-matrix.json": check_retry_matrix,
        "domain-scope-matrix.json": check_domain_matrix,
        "authority-transfer-matrix.json": check_transfer_matrix,
        "idempotency-generation-conflict.json": check_idempotency,
        "interface-peer-matrix.json": check_interface_matrix,
        "discovery-audit-matrix.json": check_discovery_audit_matrix,
        "boundary-validation-matrix.json": check_boundary_matrix,
        "frame-credit-drop.json": check_frames,
        "ui-tree-invalidation.json": check_tree,
        "version-negotiation.json": check_versions,
        "stale-claim-session-fence.json": check_stale,
        "human-credential-replay-scope.json": check_human,
        "emergency-fence-only.json": check_emergency,
        "privacy-redaction.json": check_privacy,
    }
    for name, check in vectors.items():
        check(load(vector_dir, name))
        print(f"ok {name}")
    check_manifest(vector_dir)
    print(f"ok {len(vectors)} Phase 1 vectors")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
