#!/usr/bin/env python3
"""Regenerate the deterministic WP1 Phase 1 domain matrices.

Standard library only. The generated files are contract/mock evidence, not
platform capability claims. Run with ``python3 -I`` from any directory.
"""

from __future__ import annotations

import hashlib
import json
from pathlib import Path
from typing import Any

SCHEMA = "mgo.phase1.test-vector.v1"
HERE = Path(__file__).resolve().parent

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
ERROR_CODES = [
    "invalid_request", "unknown_device", "device_claimed", "ownership_uncertain",
    "stale_claim", "stale_session", "stale_fence", "invalid_lease", "lease_expired",
    "actor_mismatch", "human_credential_invalid", "human_credential_replayed",
    "human_credential_wrong_scope", "human_action_not_authorized", "broker_unavailable",
    "idempotency_conflict", "idempotency_unavailable", "ledger_unavailable", "ledger_corrupt",
    "audit_unavailable", "fence_journal_unavailable", "stale_reference", "tree_invalidated",
    "unsupported_capability", "capability_unavailable", "permission_denied",
    "deadline_exceeded", "cancellation_unsupported", "protocol_version_incompatible",
    "protocol_version_mismatch", "backend_error", "backend_disconnected", "backend_timeout",
    "outcome_unknown", "transfer_incomplete", "transfer_rejected", "authority_transferred",
    "internal_error",
]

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

PHASES = [
    "requested", "source_sealed", "reconciled", "exported", "staged",
    "commit_authorized", "active", "ready", "completed", "aborted",
]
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


def write_json(name: str, document: dict[str, Any]) -> None:
    path = HERE / name
    path.write_text(json.dumps(document, indent=2, ensure_ascii=False) + "\n", encoding="utf-8")


def result_matrix() -> dict[str, Any]:
    rows = []
    for state in STATES:
        for outcome in OUTCOMES:
            for dispatched in DISPATCH:
                rows.append({
                    "state": state,
                    "outcome": outcome,
                    "was_dispatched": dispatched,
                    "valid": (state, outcome, dispatched) in VALID_RESULTS,
                })
    effect_rows = []
    delivery_uncertainty_rows = []
    for effect in EFFECTS:
        for delivery in DELIVERIES:
            for evidence in (False, True):
                requires_evidence = effect in {"confirmed", "not_observed", "contradicted"}
                dispatched = True
                delivery_valid = (
                    (delivery == "not_delivered" and dispatched is False)
                    or delivery == "delivery_uncertain"
                    or (delivery in {"delivered_unverified", "delivered_verified"} and dispatched is True)
                    or delivery == "unknown"
                )
                expected = delivery_valid and (not requires_evidence or evidence) and (
                    (effect == "confirmed") == (delivery == "delivered_verified")
                )
                effect_rows.append({
                    "state": "completed",
                    "outcome": "completed",
                    "was_dispatched": dispatched,
                    "effect_confirmation": effect,
                    "delivery_disposition": delivery,
                    "observation_evidence_present": evidence,
                    "valid": expected,
                })
    for state, outcome, dispatched in sorted(VALID_RESULTS, key=repr):
        for delivery in DELIVERIES:
            delivery_valid = (
                (delivery == "not_delivered" and dispatched is False)
                or delivery in {"delivery_uncertain", "unknown"}
                or (delivery in {"delivered_unverified", "delivered_verified"} and dispatched is True)
            )
            delivery_uncertainty_rows.append({
                "state": state,
                "outcome": outcome,
                "was_dispatched": dispatched,
                "delivery_disposition": delivery,
                "valid": delivery_valid,
            })
    return {
        "schema": SCHEMA,
        "scenario": "exhaustive_historical_result_table_and_effect_delivery_compatibility_deltas",
        "historical_dimensions": {
            "states": STATES,
            "outcomes": OUTCOMES,
            "was_dispatched_values": DISPATCH,
        },
        "historical_rows": rows,
        "historical_counts": {"total": 198, "valid": 20, "invalid": 178},
        "compatibility_delta": {
            "historical_table_preserved": True,
            "effect_confirmation_values": EFFECTS,
            "delivery_disposition_values": DELIVERIES,
            "observation_evidence_required_for": ["confirmed", "not_observed", "contradicted"],
            "confirmed_requires_and_is_required_by": "delivered_verified",
            "rows": effect_rows,
        },
        "adapter_dispatch_and_backend_delivery_are_independent": {
            "rule": "delivery_uncertain_accepts_proven_adapter_dispatch_and_uncertain_backend_delivery",
            "rows": delivery_uncertainty_rows,
        },
        "reconciled_at_rule": "actual_authority_observation_never_acceptance_or_receipt_time",
    }


def target_result_semantics() -> dict[str, Any]:
    base = {
        "schema_version": {"major": 1, "minor": 0},
        "authority_scope": scope("local_desktop", target="target-desktop"),
        "session_id": "session-target",
        "claim_id": "claim-target",
        "claim_epoch": 1,
        "fence_epoch": 7,
        "actor_id": "actor-target",
        "operation_id": "123e4567-e89b-42d3-a456-426614174100",
        "state": "completed",
        "outcome": "completed",
        "was_dispatched": True,
        "effect_confirmation": "not_requested",
        "delivery_disposition": "delivered_unverified",
        "lease_invalidated": False,
        "error": None,
        "evidence": None,
        "accepted_at": 10,
        "dispatched_at": 12,
        "finished_at": 20,
        "reconciled_at": None,
    }
    evidence = {
        "evidence_id": "evidence-target",
        "kind": "mock_contract",
        "source": "mock-backend",
        "source_version": "1",
        "observed_at": 19,
        "hash": "07" * 32,
        "interpretation": "mock-observation",
    }
    cases = []

    def case(name: str, expected_valid: bool, **updates: Any) -> None:
        value = dict(base)
        value.update(updates)
        cases.append({"name": name, "expected_valid": expected_valid, "result": value})

    case("valid_without_phone_device_id", True)
    case("valid_independent_lease_invalidation", True, lease_invalidated=True)
    case("valid_accepted_without_fabricated_times", True, state="accepted", outcome="pending", was_dispatched=False, delivery_disposition="not_delivered", dispatched_at=None, finished_at=None)
    case("unevidenced_confirmed", False, effect_confirmation="confirmed", delivery_disposition="delivered_verified")
    case("unevidenced_not_observed", False, effect_confirmation="not_observed")
    case("unevidenced_contradicted", False, effect_confirmation="contradicted")
    case("evidenced_confirmed", True, effect_confirmation="confirmed", delivery_disposition="delivered_verified", evidence=evidence)
    case("contradictory_confirmed_delivery", False, effect_confirmation="confirmed", evidence=evidence)
    case("contradictory_verified_effect", False, delivery_disposition="delivered_verified")
    case("true_dispatch_requires_time", False, dispatched_at=None)
    case("dispatch_before_acceptance", False, dispatched_at=9)
    case("finish_before_dispatch", False, finished_at=11)
    case("terminal_requires_finish", False, finished_at=None)
    case("nonterminal_rejects_finish", False, state="dispatched", outcome="pending")
    case("unknown_requires_reconciliation", False, state="outcome_unknown", outcome="unknown", was_dispatched=None, dispatched_at=None, error="outcome_unknown")
    case("valid_unknown_preserves_actual_reconciliation_time", True, state="outcome_unknown", outcome="unknown", was_dispatched=None, effect_confirmation="unknown", delivery_disposition="unknown", dispatched_at=None, error="outcome_unknown", reconciled_at=20)
    case("reconciliation_before_finish", False, state="outcome_unknown", outcome="unknown", was_dispatched=None, dispatched_at=None, error="outcome_unknown", reconciled_at=19)
    case("adapter_dispatch_with_uncertain_backend_delivery", True, delivery_disposition="delivery_uncertain")
    return {
        "schema": SCHEMA,
        "scenario": "target_general_results_share_full_identity_free_result_semantics",
        "required_fields": sorted(base),
        "observation_evidence_required_for": ["confirmed", "not_observed", "contradicted"],
        "confirmed_iff_delivered_verified": True,
        "lease_invalidated_is_independent_and_required": True,
        "cases": cases,
        "missing_lease_invalidated_result": {key: value for key, value in base.items() if key != "lease_invalidated"},
    }


def retry_decision(delivery: str, key: str, stage: str, destination: str) -> dict[str, Any]:
    owner = "destination" if stage == "after_transfer" else "source"
    error = None
    redispatch = False
    # Recovery/authority admission precedes payload comparison. During transfer
    # the source admits no new mutation; after transfer an incomplete import
    # cannot establish destination lookup completeness, including conflicts.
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
    return {
        "delivery_disposition": delivery,
        "key_mode": key,
        "transfer_stage": stage,
        "destination_state": destination,
        "authority_owner": owner,
        "disposition": disposition,
        "redispatch_allowed": redispatch,
        "error": error,
        "normative_ready_state": stage == "after_transfer" and destination == "ready",
    }


def retry_matrix() -> dict[str, Any]:
    rows = [
        retry_decision(delivery, key, stage, destination)
        for delivery in DELIVERIES
        for key in KEY_MODES
        for stage in STAGES
        for destination in DESTINATION_STATES
    ]
    return {
        "schema": SCHEMA,
        "scenario": "exhaustive_delivery_retry_decisions_before_during_and_after_transfer",
        "dimensions": {
            "delivery_dispositions": DELIVERIES,
            "key_modes": KEY_MODES,
            "transfer_stages": STAGES,
            "destination_states": DESTINATION_STATES,
        },
        "counts": {"total": 135, "normative_ready_state": 15, "recovery": 120},
        "normative_ready_state_definition": "transfer_stage=after_transfer AND destination_state=ready",
        "rules": {
            "same_key_never_redispatches": True,
            "same_key_different_payload": "idempotency_conflict_after_transfer_completeness_precedes_payload_comparison",
            "new_key_requires_proven_not_delivered_and_ready_authority": True,
            "incomplete_import": "transfer_incomplete_precedes_payload_comparison",
            "active_destination": "retained_key_status_only_no_new_mutation",
            "source_during_transfer": "no_new_mutation_precedes_payload_comparison",
        },
        "rows": rows,
    }


def scope(direction: str, *, remote: str = "absent", target: str = "target-a") -> dict[str, Any]:
    mode = "desktop_installation" if direction in {"local_desktop", "connected_phone"} else "mobile_embedded"
    kind = {
        "local_desktop": "desktop_app",
        "connected_computer": "desktop_app",
        "connected_phone": "connected_phone",
        "local_phone": "phone_app_surface",
    }[direction]
    value: dict[str, Any] = {
        "target_lineage_id": "lineage-a",
        "target_id": target,
        "target_kind": kind,
        "deployment_mode": mode,
        "control_direction": direction,
        "device_id": "device-a" if kind == "connected_phone" else None,
        "app_id": None if kind == "connected_phone" else "app-a",
        "surface_id": "surface-a" if kind == "phone_app_surface" else None,
        "origin_peer_id": None,
        "pairing_id": None,
        "remote_principal_id": None,
        "remote_session_generation": None,
    }
    if remote != "absent":
        value.update({
            "origin_peer_id": "peer-remote",
            "pairing_id": "pairing-a",
            "remote_principal_id": "principal-a",
            "remote_session_generation": 2 if remote == "session" else None,
        })
    return value


def domain_matrix() -> dict[str, Any]:
    cases: list[dict[str, Any]] = []
    for direction in DIRECTIONS:
        for remote in ("absent", "identity_only", "session"):
            value = scope(direction, remote=remote)
            cases.append({
                "name": f"{direction}_{remote}",
                "authority_scope": value,
                "expected_authority_valid": True,
                "expected_original_scope_valid": remote != "identity_only",
            })
    invalid: list[tuple[str, dict[str, Any]]] = []
    partial = scope("connected_phone", remote="session")
    partial["remote_principal_id"] = None
    invalid.append(("partial_remote_identity", partial))
    generation = scope("local_desktop")
    generation["remote_session_generation"] = 2
    invalid.append(("remote_generation_without_identity", generation))
    wrong_kind = scope("local_desktop")
    wrong_kind["target_kind"] = "connected_phone"
    invalid.append(("wrong_target_kind", wrong_kind))
    wrong_mode = scope("local_phone")
    wrong_mode["deployment_mode"] = "desktop_installation"
    invalid.append(("wrong_deployment_mode", wrong_mode))
    desktop_device = scope("local_desktop")
    desktop_device["device_id"] = "device-a"
    invalid.append(("desktop_with_phone_device_id", desktop_device))
    phone_without_surface = scope("local_phone")
    phone_without_surface["surface_id"] = None
    invalid.append(("phone_surface_without_surface_id", phone_without_surface))
    for name, value in invalid:
        cases.append({
            "name": name,
            "authority_scope": value,
            "expected_authority_valid": False,
            "expected_original_scope_valid": False,
        })
    return {
        "schema": SCHEMA,
        "scenario": "both_deployment_modes_all_control_directions_and_remote_context_validation",
        "deployment_modes": ["desktop_installation", "mobile_embedded"],
        "control_directions": DIRECTIONS,
        "target_kinds": ["desktop_app", "connected_phone", "phone_app_surface"],
        "device_id_rule": "stable_connected_phone_identity_only",
        "cases": cases,
    }


def transfer_orientation(name: str, source_direction: str, destination_direction: str) -> dict[str, Any]:
    source_scope = scope(source_direction, target=f"target-{name}-source")
    destination_scope = scope(destination_direction, target=f"target-{name}-destination")
    source_scope["target_lineage_id"] = "lineage-transfer"
    destination_scope["target_lineage_id"] = "lineage-transfer"
    pairing_id = f"pairing-{name}"
    remote_principal_id = f"principal-{name}"
    host_scope = destination_scope if source_direction == "local_phone" else source_scope
    host_scope.update({
        "origin_peer_id": f"peer-{name}-computer",
        "pairing_id": pairing_id,
        "remote_principal_id": remote_principal_id,
        "remote_session_generation": 2,
    })
    orientation = "host_to_phone" if source_direction == "connected_phone" else "phone_to_host"
    return {
        "name": name,
        "target_lineage_id": "lineage-transfer",
        "transfer_id": f"transfer-{name}",
        "source": {
            "authority_scope": source_scope,
            "target_id": f"target-{name}-source",
            "epoch": 7,
            "peer_id": f"peer-{name}-source",
        },
        "destination": {
            "authority_scope": destination_scope,
            "target_id": f"target-{name}-destination",
            "epoch": 8,
            "peer_id": f"peer-{name}-destination",
        },
        "pairing_id": pairing_id,
        "transfer_grant": {
            "grant_id": f"grant-{name}",
            "pairing_id": pairing_id,
            "source_peer_id": f"peer-{name}-source",
            "destination_peer_id": f"peer-{name}-destination",
            "target_lineage_id": "lineage-transfer",
            "source_target_id": f"target-{name}-source",
            "destination_target_id": f"target-{name}-destination",
            "orientation": orientation,
            "remote_principal_id": remote_principal_id,
            "issued_at": 5,
            "expires_at": 100,
        },
    }


def transfer_matrix() -> dict[str, Any]:
    orientations = [
        transfer_orientation("host_to_phone", "connected_phone", "local_phone"),
        transfer_orientation("phone_to_host", "local_phone", "connected_phone"),
    ]
    phase_rows = []
    crash_rows = []
    import_rows = []
    scenarios = []
    boundaries = [
        "before_request", "after_request", "after_source_sealed", "after_reconciled",
        "after_exported", "after_staged", "after_commit_authorized", "before_activation",
        "after_activation_before_ack", "after_ack_before_ready", "after_ready_before_completed",
    ]
    faults = [
        "truncated", "corrupt", "unauthenticated", "missing_record", "incorrect_record_count",
        "duplicate_record", "duplicate_durable_tuple", "conflicting_durable_tuple",
        "duplicate_alias", "conflicting_alias", "tampered_record_hash", "tampered_manifest_hash",
        "wrong_orientation", "wrong_pairing", "wrong_grant",
    ]
    for orientation in orientations:
        name = orientation["name"]
        for phase in PHASES:
            phase_rows.append({
                "orientation": name,
                "phase": phase,
                "ledger_owner": "destination" if phase in {"active", "ready", "completed"} else "source",
                "new_mutation_allowed": phase in {"ready", "completed"},
                "admitted_work_may_finish": phase in {"requested", "ready", "completed"},
                "recovery_action": RECOVERY[phase],
            })
        for boundary in boundaries:
            crash_rows.append({
                "orientation": name,
                "boundary": boundary,
                "new_mutation_allowed": boundary == "after_ready_before_completed",
                "admitted_work_may_finish": boundary in {
                    "before_request", "after_request", "after_ready_before_completed",
                },
                "redispatch_allowed": False,
                "same_transfer_id_required": True,
                "resolved_phase": {
                    "before_request": "requested", "after_request": "requested",
                    "after_source_sealed": "source_sealed", "after_reconciled": "reconciled",
                    "after_exported": "exported", "after_staged": "staged",
                    "after_commit_authorized": "commit_authorized", "before_activation": "commit_authorized",
                    "after_activation_before_ack": "active", "after_ack_before_ready": "active",
                    "after_ready_before_completed": "ready",
                }[boundary],
            })
        for fault in faults:
            import_rows.append({
                "orientation": name,
                "import_fault": fault,
                "fail_closed": True,
                "new_mutation_allowed": False,
                "retained_key_admission_allowed": False,
                "error": "transfer_rejected" if fault == "unauthenticated" else "transfer_incomplete",
            })
        scenarios.extend([
            {
                "orientation": name, "name": "same_key_unknown", "phase": "ready",
                "delivery_disposition": "unknown", "key_mode": "same_key_same_payload",
                "expected": "observe_and_reconcile", "redispatch_allowed": False,
            },
            {
                "orientation": name, "name": "same_key_not_delivered", "phase": "ready",
                "delivery_disposition": "not_delivered", "key_mode": "same_key_same_payload",
                "expected": "return_retained", "redispatch_allowed": False,
            },
            {
                "orientation": name, "name": "same_key_different_payload", "phase": "ready",
                "delivery_disposition": "not_delivered", "key_mode": "same_key_different_payload",
                "expected": "idempotency_conflict", "redispatch_allowed": False,
            },
            {
                "orientation": name, "name": "missing_alias", "phase": "active",
                "expected": "transfer_incomplete", "redispatch_allowed": False,
                "new_mutation_allowed": False,
            },
            {
                "orientation": name, "name": "corrupt_alias", "phase": "active",
                "expected": "transfer_incomplete", "redispatch_allowed": False,
                "new_mutation_allowed": False,
            },
            {
                "orientation": name, "name": "lost_activation_ack", "phase": "active",
                "expected": "resolve_durable_activation_receipt", "redispatch_allowed": False,
                "source_dispatch_allowed": False, "second_activation_commit_allowed": False,
            },
            {
                "orientation": name, "name": "source_restart_after_activation", "phase": "active",
                "expected": "source_remains_sealed", "redispatch_allowed": False,
                "source_dispatch_allowed": False,
            },
            {
                "orientation": name, "name": "destination_restart_before_ready", "phase": "active",
                "expected": "revalidate_destination_before_ready", "redispatch_allowed": False,
                "new_mutation_allowed": False,
            },
        ])
    return {
        "schema": SCHEMA,
        "scenario": "both_authority_transfer_orientations_single_owner_epoch_and_alias_continuity",
        "orientations": orientations,
        "invariants": {
            "source_and_destination_target_ids_may_differ": True,
            "target_lineage_id_is_stable": True,
            "original_durable_tuple_is_immutable": True,
            "operation_lineage_and_alias_continuity_required": True,
            "source_epoch_never_reopens": True,
            "exactly_one_ledger_owner": True,
            "same_key_never_redispatches": True,
            "unknown_outcome_is_preserved": True,
            "no_mutation_until_ready": True,
            "readiness_requires_confirmed_held_input_cleanup": True,
        },
        "phase_rows": phase_rows,
        "crash_rows": crash_rows,
        "import_fault_rows": import_rows,
        "scenario_rows": scenarios,
    }


def idempotency_matrix() -> dict[str, Any]:
    first = scope("connected_phone", remote="session")
    second = scope("connected_phone", remote="session")
    third = scope("connected_phone", remote="session")
    second["remote_session_generation"] = 3
    third["remote_session_generation"] = 4
    return {
        "schema": SCHEMA,
        "scenario": "authority_target_actor_key_survives_generations_but_hash_conflict_is_rejected",
        "ledger_key_fields": ["authority_scope", "target_id", "actor_id", "idempotency_key"],
        "authority_scope_normalization": "remote_session_generation_is_removed_from_key_but_retained_in_original_scope",
        "generation_fields_excluded_from_ledger_key": [
            "session_id", "session_generation", "claim_id", "claim_epoch", "fence_epoch",
            "daemon_boot_id", "transport_generation", "remote_session_generation",
        ],
        "first_scope": {
            "authority_scope": first,
            "claim_id": "claim-a", "claim_epoch": 1, "daemon_instance_id": "daemon-a",
            "os_user_id": "user-a", "os_session_id": "login-a", "transport_generation": 1,
            "session_id": "session-1", "session_generation": 1, "fence_epoch": 7,
        },
        "successor_scope": {
            "authority_scope": second,
            "claim_id": "claim-a", "claim_epoch": 2, "daemon_instance_id": "daemon-a",
            "os_user_id": "user-a", "os_session_id": "login-a", "transport_generation": 2,
            "session_id": "session-2", "session_generation": 2, "fence_epoch": 8,
        },
        "reconnect_scope": {
            "authority_scope": third,
            "claim_id": "claim-a", "claim_epoch": 2, "daemon_instance_id": "daemon-a",
            "os_user_id": "user-a", "os_session_id": "login-a", "transport_generation": 3,
            "session_id": "session-3", "session_generation": 3, "fence_epoch": 8,
        },
        "first_reservation": {
            "authority_scope": first, "target_id": "target-a", "actor_id": "actor-a",
            "idempotency_key": "retry-a", "canonical_hash": "01" * 32,
            "operation_id": "123e4567-e89b-42d3-a456-426614174000", "requested_at": 10,
        },
        "duplicate_reservation_after_generation_change": {
            "authority_scope": second, "target_id": "target-a", "actor_id": "actor-a",
            "idempotency_key": "retry-a", "canonical_hash": "01" * 32,
            "operation_id": "123e4567-e89b-42d3-a456-426614174001", "requested_at": 20,
        },
        "reconnect_reservation": {
            "authority_scope": third, "target_id": "target-a", "actor_id": "actor-a",
            "idempotency_key": "retry-a", "canonical_hash": "01" * 32,
            "operation_id": "123e4567-e89b-42d3-a456-426614174002", "requested_at": 25,
        },
        "conflicting_reservation_after_generation_change": {
            "authority_scope": second, "target_id": "target-a", "actor_id": "actor-a",
            "idempotency_key": "retry-a", "canonical_hash": "02" * 32,
            "operation_id": "123e4567-e89b-42d3-a456-426614174003", "requested_at": 30,
        },
        "expected": {
            "first": "reserved", "duplicate": "duplicate_in_progress", "reconnect": "duplicate_in_progress",
            "duplicate_operation_id": "123e4567-e89b-42d3-a456-426614174000",
            "conflict": "conflict", "stored_hash": "01" * 32, "supplied_hash": "02" * 32,
            "redispatch_allowed": False,
        },
        "proposed_minimum_retention_ms": 86400000,
        "retention_status": "proposal_pending_rescoped_contract_review",
        "sole_owner": "authority_selected_by_target_scope",
    }


def interface_matrix() -> dict[str, Any]:
    negotiations = []
    for interface in INTERFACES:
        negotiations.extend([
            {
                "interface": interface,
                "requested": ["describe_target", "act"],
                "policy_allowed": ["act", "observe_state"],
                "expected_enabled": ["act"],
                "expected_outcome": "negotiated",
            },
            {
                "interface": interface,
                "requested": ["describe_target", "act"],
                "policy_allowed": ["observe_state"],
                "expected_enabled": [],
                "expected_outcome": "rejected",
                "expected_error": "permission_denied",
            },
            {
                "interface": interface,
                "requested": ["act"],
                "policy_allowed": ["act"],
                "server_major": 2,
                "expected_enabled": [],
                "expected_outcome": "incompatible",
                "expected_error": "protocol_version_incompatible",
            },
        ])
    return {
        "schema": SCHEMA,
        "scenario": "harness_neutral_negotiation_capability_filter_error_mapping_and_peer_lifecycle",
        "interfaces": INTERFACES,
        "harness_operations": [
            "discover_targets", "describe_target", "describe_capabilities", "acquire_session",
            "observe_state", "snapshot_tree", "subscribe_frames", "act", "cancel", "takeover",
            "emergency_fence", "release_session", "subscribe_events", "get_audit_summary",
            "pair", "authenticate", "negotiate", "open_session", "renew_session", "fence_session",
            "revoke_pairing", "close_session", "map_remote_principal", "authorize_remote_request",
            "reconcile_remote_state", "issue_remote_lease", "renew_remote_lease", "fence_remote_lease",
            "revoke_remote_lease", "transfer_manifest", "authorize_activation", "commit_activation",
            "get_activation_status", "mark_destination_ready", "abort_transfer",
        ],
        "peer_operations": [
            "pair", "authenticate", "negotiate", "open_session", "renew_session", "fence_session",
            "revoke_pairing", "close_session", "map_remote_principal", "authorize_remote_request",
            "reconcile_remote_state", "issue_remote_lease", "renew_remote_lease", "fence_remote_lease",
            "revoke_remote_lease", "transfer_manifest", "authorize_activation", "commit_activation",
            "get_activation_status", "mark_destination_ready", "abort_transfer",
        ],
        "audit_summary": {"request": "get_audit_summary", "response": "audit_summary", "records_are_typed": True},
        "cancellation_audit": {"operation_id_required": True, "new_idempotency_key_required": False},
        "four_way_attribution_fields": [
            "human_confirmation", "remote_principal_id", "phone_app_id", "paired_computer_peer_id",
        ],
        "direction_d_lifecycle": [
            {"operation": "issue_remote_lease", "requires_session_claim_fence": True},
            {"operation": "renew_remote_lease", "extends_expiry_without_widening_actions": True},
            {"operation": "revoke_remote_lease", "invalidates_immediately": True},
            {"operation": "expiry", "invalidates_at_expires_at": True},
            {"operation": "reconnect", "advances_session_generation_and_invalidates_prior_lease": True},
            {"operation": "fence_remote_lease", "requires_advanced_fence_epoch": True},
        ],
        "human_confirmation_operations": [
            "revoke_pairing", "fence_session", "close_session", "map_remote_principal",
            "fence_remote_lease", "revoke_remote_lease", "transfer_manifest",
            "authorize_activation", "commit_activation", "mark_destination_ready", "abort_transfer",
        ],
        "negotiation_rows": negotiations,
        "capability_rows": [
            {"actor_class": "ai_or_untrusted_same_user", "expected_visible": ["act", "observe"]},
            {"actor_class": "human_broker_verified", "expected_visible": ["act", "human", "observe"]},
        ],
        "capability_fixture": {
            "observe": {"permissions": [], "availability": "available"},
            "act": {"permissions": ["input"], "availability": "available"},
            "human": {"permissions": ["human_only"], "availability": "available"},
            "revoked": {"permissions": ["input"], "availability": "permission_denied"},
        },
        "visibility_rule": {
            "allowed_permissions": ["human_only", "input"],
            "human_only_permissions": ["human_only"],
        },
        "filtering_grants_authority": False,
        "interface_error_rows": [{"error": error, "mapped_error": error} for error in ERROR_CODES],
        "peer_error_rows": [
            {"error": "invalid_request", "mapped_error": "invalid_request"},
            {"error": "unauthenticated", "mapped_error": "permission_denied"},
            {"error": "pairing_revoked", "mapped_error": "permission_denied"},
            {"error": "pairing_expired", "mapped_error": "permission_denied"},
            {"error": "permission_denied", "mapped_error": "permission_denied"},
            {"error": "stale_session", "mapped_error": "stale_session"},
            {"error": "stale_fence", "mapped_error": "stale_fence"},
            {"error": "version_mismatch", "mapped_error": "protocol_version_mismatch"},
            {"error": "policy_denied", "mapped_error": "permission_denied"},
            {"error": "authority_unavailable", "mapped_error": "ledger_unavailable"},
            {"error": "outcome_unknown", "mapped_error": "outcome_unknown"},
            {"error": "internal", "mapped_error": "internal_error"},
        ],
        "peer_lifecycle_rows": [
            {"name": "pair_authenticated", "pairing_id": "pairing-a", "accepted": True, "dispatch_allowed": False},
            {"name": "authenticate_authenticated", "pairing_id": "pairing-a", "accepted": True, "dispatch_allowed": False},
            {"name": "pairing_revoked", "pairing_id": "pairing-a", "accepted": False, "dispatch_allowed": False, "error": "pairing_revoked"},
            {"name": "pairing_expired", "pairing_id": "pairing-a", "accepted": False, "dispatch_allowed": False, "error": "pairing_expired"},
            {"name": "reconnect_generation_1", "pairing_id": "pairing-a", "remote_session_generation": 1, "accepted": True, "dispatch_allowed": True},
            {"name": "reconnect_generation_2", "pairing_id": "pairing-a", "remote_session_generation": 2, "accepted": True, "dispatch_allowed": True, "prior_generation_fenced": True},
            {"name": "stale_remote_session", "pairing_id": "pairing-a", "remote_session_generation": 1, "accepted": False, "dispatch_allowed": False, "error": "stale_session"},
            {"name": "caller_actor_assertion", "pairing_id": "pairing-a", "accepted": False, "authoritative": False, "dispatch_allowed": False, "error": "permission_denied"},
        ],
        "secret_proof_debug": "[redacted]",
    }


def discovery_audit_matrix() -> dict[str, Any]:
    rows = []
    for operation in ("discover_targets", "get_audit_summary"):
        for limit in (0, 1, 100, 101):
            rows.append({
                "operation": operation,
                "kind": "request_limit",
                "limit": limit,
                "valid": 1 <= limit <= 100,
            })
        for count in (0, 1, 100, 101):
            rows.append({
                "operation": operation,
                "kind": "response_count",
                "count": count,
                "valid": count <= 100,
            })
    rows.extend([
        {"operation": "discover_targets", "kind": "duplicate_target_id", "valid": False},
        {"operation": "discover_targets", "kind": "invalid_authority_scope", "valid": False},
        {"operation": "get_audit_summary", "kind": "invalid_audit_record", "valid": False},
        {"operation": "discover_targets", "kind": "unknown_field", "valid": False},
        {"operation": "get_audit_summary", "kind": "unknown_field", "valid": False},
    ])
    return {
        "schema": SCHEMA,
        "scenario": "typed_discovery_and_audit_summary_operations_do_not_rely_only_on_runtime_events",
        "request_operations": ["discover_targets", "get_audit_summary"],
        "response_operations": ["targets", "audit_summary"],
        "rows": rows,
    }


def compact_json(value: Any) -> str:
    return json.dumps(value, sort_keys=True, separators=(",", ":"), ensure_ascii=False)


def duplicate_field_row(boundary: str, value: dict[str, Any], field: str) -> dict[str, Any]:
    assert field in value
    # Duplicate the exact serialized value. A permissive JSON parser collapses
    # this to `value`; each reviewed Serde boundary must instead reject it.
    duplicated = json.dumps(value[field], sort_keys=True, separators=(",", ":"), ensure_ascii=False)
    return {
        "boundary": boundary,
        "field": field,
        "valid_json": compact_json(value),
        "json": "{" + json.dumps(field) + ":" + duplicated + "," + compact_json(value)[1:],
        "valid": False,
        "reason": "duplicate_known_field",
    }


def transferred_record_parser_fixture() -> dict[str, Any]:
    authority = {
        "target_lineage_id": "lineage-a",
        "target_id": "target-a",
        "target_kind": "connected_phone",
        "deployment_mode": "desktop_installation",
        "control_direction": "connected_phone",
        "device_id": "device-a",
        "app_id": None,
        "surface_id": None,
        "origin_peer_id": None,
        "pairing_id": None,
        "remote_principal_id": None,
        "remote_session_generation": None,
    }
    record = {
        "operation_lineage_id": "123e4567-e89b-42d3-a456-426614174000",
        "alias": {
            "alias_id": "alias-a",
            "original_authority_scope": authority,
            "original_target_id": "target-a",
            "actor_id": "actor-a",
            "idempotency_key": "retry-a",
            "canonical_hash": "11" * 32,
            "original_payload_hash": "22" * 32,
            "operation_lineage_id": "123e4567-e89b-42d3-a456-426614174000",
        },
        "record": {
            "device_id": "device-a",
            "actor_id": "actor-a",
            "original_scope": {
                "authority": authority,
                "actor_id": "actor-a",
                "claim_scope": {
                    "device_id": "device-a",
                    "claim_id": "claim-a",
                    "claim_epoch": 1,
                    "daemon_instance_id": "daemon-a",
                    "os_user_id": "user-a",
                    "os_session_id": "login-a",
                    "transport_generation": 1,
                },
                "claim_id": "claim-a",
                "session_id": "session-a",
                "session_generation": 1,
                "claim_epoch": 1,
                "fence_epoch": 7,
            },
            "idempotency_key": "retry-a",
            "canonical_hash": "11" * 32,
            "operation_id": "123e4567-e89b-42d3-a456-426614174000",
            "state": "in_progress",
            "accepted_at": 1,
            "dispatch_intent": "not_recorded",
            "backend_receipt": None,
            "terminal_result": None,
            "target_terminal_result": None,
        },
        "source_authority_scope": authority,
        "effect_confirmation": "pending",
        "delivery_disposition": "delivery_uncertain",
        "required_input_cleanup": ["key"],
        "record_hash": "00" * 32,
    }
    without_hash = {key: value for key, value in record.items() if key != "record_hash"}
    record["record_hash"] = hashlib.sha256(compact_json(without_hash).encode("utf-8")).hexdigest()
    return record


def duplicate_known_field_rows() -> list[dict[str, Any]]:
    actor = {
        "actor_id": "actor-a",
        "actor_class": "ai_or_untrusted_same_user",
        "os_user_id": None,
        "os_session_id": None,
        "harness": None,
    }
    request = {"actor": actor, "include_unavailable": False, "limit": 100}
    payload = {"op": "discover_targets", "params": {"request": request}}
    envelope = {
        "version": {"major": 1, "minor": 0},
        "schema_version": {"major": 1, "minor": 0},
        "request_id": "request-a",
        "correlation_id": "correlation-a",
        "payload": payload,
    }
    action_envelope = {
        "operation_id": "123e4567-e89b-42d3-a456-426614174000",
        "device_id": "device-a",
        "authority_scope": {
            "target_lineage_id": "lineage-a",
            "target_id": "target-a",
            "target_kind": "connected_phone",
            "deployment_mode": "desktop_installation",
            "control_direction": "connected_phone",
            "device_id": "device-a",
            "app_id": None,
            "surface_id": None,
            "origin_peer_id": None,
            "pairing_id": None,
            "remote_principal_id": None,
            "remote_session_generation": None,
        },
        "target_id": "target-a",
        "surface_id": None,
        "session_id": "session-a",
        "claim_id": "claim-a",
        "claim_epoch": 1,
        "fence_epoch": 7,
        "actor": actor,
        "action": {"action": "tap", "params": {"x": 10, "y": 20}},
        "preconditions": [],
        "wait_predicate": None,
        "postconditions": [],
        "held_inputs": [],
        "deadline": {"clock_id": "boot-a", "millis": 50000},
        "timeout_ms": 1000,
        "idempotency_key": "retry-a",
        "request_id": "request-a",
        "correlation_id": "correlation-a",
        "cancellation_token": None,
    }
    return [
        duplicate_field_row("envelope", envelope, "request_id"),
        duplicate_field_row("payload", payload, "op"),
        duplicate_field_row("request", request, "limit"),
        duplicate_field_row("actor", actor, "actor_id"),
        duplicate_field_row("action", action_envelope, "operation_id"),
        duplicate_field_row("transfer_record", transferred_record_parser_fixture(), "operation_lineage_id"),
    ]


def boundary_matrix() -> dict[str, Any]:
    request_rows = [
        {"boundary": "request_bytes", "size": 0, "valid": False},
        {"boundary": "request_bytes", "size": 1_048_576, "valid": True},
        {"boundary": "request_bytes", "size": 1_048_577, "valid": False},
    ]
    text_rows = [
        {"boundary": "text", "size": 16_384, "valid": True},
        {"boundary": "text", "size": 16_385, "valid": False},
        {"boundary": "evidence_interpretation", "size": 16_384, "valid": True},
        {"boundary": "evidence_interpretation", "size": 16_385, "valid": False},
    ]
    proof_rows = [
        {"boundary": "proof", "size": 1, "valid": True},
        {"boundary": "proof", "size": 65_536, "valid": True},
        {"boundary": "proof", "size": 0, "valid": False},
        {"boundary": "proof", "size": 65_537, "valid": False},
    ]
    collection_rows = [
        {"boundary": "collection", "count": 1_024, "valid": True},
        {"boundary": "collection", "count": 1_025, "valid": False},
        {"boundary": "transfer_records", "count": 4_096, "valid": True},
        {"boundary": "transfer_records", "count": 4_097, "valid": False},
        {"boundary": "observation_nodes", "count": 4_096, "valid": True},
        {"boundary": "observation_nodes", "count": 4_097, "valid": False},
    ]
    duplicate_rows = duplicate_known_field_rows()
    return {
        "schema": SCHEMA,
        "scenario": "public_domain_peer_transfer_and_wire_bounds_and_duplicate_known_fields",
        "limits": {
            "request_bytes": 1_048_576,
            "text_bytes": 16_384,
            "proof_bytes": 65_536,
            "evidence_bytes": 16_384,
            "collection_items": 1_024,
            "transfer_records": 4_096,
            "capability_records": 256,
            "observation_nodes": 4_096,
        },
        "request_rows": request_rows,
        "text_rows": text_rows,
        "proof_rows": proof_rows,
        "collection_rows": collection_rows,
        "duplicate_known_field_rows": duplicate_rows,
    }


def regenerate_manifest() -> None:
    entries = []
    for path in sorted(HERE.glob("*.json")):
        if path.name == "manifest.json":
            continue
        entries.append({"file": path.name, "sha256": hashlib.sha256(path.read_bytes()).hexdigest()})
    write_json("manifest.json", {"schema": SCHEMA, "vectors": entries})


def main() -> None:
    write_json("operation-result-matrix.json", result_matrix())
    write_json("delivery-retry-matrix.json", retry_matrix())
    write_json("domain-scope-matrix.json", domain_matrix())
    write_json("authority-transfer-matrix.json", transfer_matrix())
    write_json("idempotency-generation-conflict.json", idempotency_matrix())
    write_json("interface-peer-matrix.json", interface_matrix())
    write_json("discovery-audit-matrix.json", discovery_audit_matrix())
    write_json("boundary-validation-matrix.json", boundary_matrix())
    write_json("target-result-semantics.json", target_result_semantics())
    regenerate_manifest()


if __name__ == "__main__":
    main()
