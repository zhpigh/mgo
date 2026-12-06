#!/usr/bin/env python3
"""Generate deterministic WP2 mock conformance fixtures and vectors.

Standard library only. This script never accesses a device, network, credential,
native API, or external service.
"""

from __future__ import annotations

import copy
import hashlib
import json
from pathlib import Path
from typing import Any

ROOT = Path(__file__).resolve().parents[1]
FIXTURES = ROOT / "fixtures"
VECTORS = ROOT / "vectors"
SCHEMA = "mgo.conformance.vector.v1"
FIXTURE_SCHEMA = "mgo.conformance.fixture-set.v1"
FINAL_WP1_MANIFEST_SHA256 = "3a0a0871fdeaccb96c780c75a5f943b0575af9e543016abe61580977bd848482"
FINAL_WP1_MANIFEST_FILES = 174

MODES = ["desktop_installation", "mobile_embedded"]
DIRECTIONS = {
    "A": ("local_desktop", "desktop_installation"),
    "B": ("connected_phone", "desktop_installation"),
    "C": ("local_phone", "mobile_embedded"),
    "D": ("connected_computer", "mobile_embedded"),
}
INTERFACES = ["mcp", "cli", "skill", "script", "sdk_api"]


def fixture(
    fixture_id: str,
    target_kind: str,
    direction: str,
    mode: str,
    authority_kind: str,
    authority_scope: str,
    device_id: str | None,
    session_id: str,
    surface_id: str,
    actor_id: str,
    pairing_id: str | None = None,
    peer_endpoint_owner: str | None = None,
    desktop_authority: str | None = None,
    target_surface_id: str | None = None,
) -> dict[str, Any]:
    return {
        "fixture_id": fixture_id,
        "mock": True,
        "target_id": f"target:{fixture_id}",
        "target_lineage_id": f"target-lineage:{fixture_id}",
        "target_kind": target_kind,
        "direction": direction,
        "mode": mode,
        "authority_kind": authority_kind,
        "authority_scope": authority_scope,
        "device_id": device_id,
        "app_id": None if target_kind == "connected_phone" else f"app:{fixture_id}",
        "target_surface_id": target_surface_id,
        "session_id": session_id,
        "surface_id": surface_id,
        "actor_id": actor_id,
        "queue_namespace": f"queue:{fixture_id}",
        "ledger_namespace": f"ledger:{fixture_id}",
        "pairing_id": pairing_id,
        "peer_endpoint_owner": peer_endpoint_owner,
        "desktop_authority": desktop_authority,
    }


FIXTURE_GROUPS = {
    "desktop-local": [
        fixture(
            "desktop-local-alpha", "desktop_app", "local_desktop", "desktop_installation",
            "host_claim", "host:desktop-alpha", None,
            "session:desktop-alpha:1", "surface:desktop-alpha:1", "actor:desktop-alpha",
            desktop_authority="computer-daemon:desktop-alpha",
        ),
        fixture(
            "desktop-local-beta", "desktop_app", "local_desktop", "desktop_installation",
            "host_claim", "host:desktop-beta", None,
            "session:desktop-beta:1", "surface:desktop-beta:1", "actor:desktop-beta",
            desktop_authority="computer-daemon:desktop-beta",
        ),
    ],
    "connected-phone": [
        fixture(
            "phone-connected-alpha", "connected_phone", "connected_phone", "desktop_installation",
            "host_claim", "host:phone-alpha", "device:phone-alpha",
            "session:phone-alpha:1", "surface:phone-alpha:1", "actor:phone-alpha",
            pairing_id="pairing:phone-alpha", peer_endpoint_owner="wp4b",
            desktop_authority="computer-daemon:phone-alpha",
        ),
        fixture(
            "phone-connected-beta", "connected_phone", "connected_phone", "desktop_installation",
            "host_claim", "host:phone-beta", "device:phone-beta",
            "session:phone-beta:1", "surface:phone-beta:1", "actor:phone-beta",
            pairing_id="pairing:phone-beta", peer_endpoint_owner="wp4b",
            desktop_authority="computer-daemon:phone-beta",
        ),
    ],
    "phone-local": [
        fixture(
            "phone-local-alpha", "phone_app_surface", "local_phone", "mobile_embedded",
            "phone_resident", "phone:resident-alpha", None,
            "session:phone-local-alpha:1", "surface:phone-local-alpha:1", "actor:phone-local-alpha",
            desktop_authority="phone-resident:alpha", target_surface_id="surface:phone-local-alpha:1",
        ),
        fixture(
            "phone-local-beta", "phone_app_surface", "local_phone", "mobile_embedded",
            "phone_resident", "phone:resident-beta", None,
            "session:phone-local-beta:1", "surface:phone-local-beta:1", "actor:phone-local-beta",
            desktop_authority="phone-resident:beta", target_surface_id="surface:phone-local-beta:1",
        ),
    ],
    "paired-computer-daemon": [
        fixture(
            "computer-daemon-paired-alpha", "desktop_app", "connected_computer", "mobile_embedded",
            "computer_daemon", "host:paired-computer-alpha", None,
            "session:paired-computer-alpha:1", "surface:paired-computer-alpha:1",
            "actor:paired-computer-alpha", pairing_id="pairing:paired-computer-alpha",
            peer_endpoint_owner="wp4b", desktop_authority="computer-daemon:paired-computer-alpha",
        ),
        fixture(
            "computer-daemon-paired-beta", "desktop_app", "connected_computer", "mobile_embedded",
            "computer_daemon", "host:paired-computer-beta", None,
            "session:paired-computer-beta:1", "surface:paired-computer-beta:1",
            "actor:paired-computer-beta", pairing_id="pairing:paired-computer-beta",
            peer_endpoint_owner="wp4b", desktop_authority="computer-daemon:paired-computer-beta",
        ),
    ],
}

ALL_FIXTURES = [item for group in FIXTURE_GROUPS.values() for item in group]
FIXTURE_BY_ID = {item["fixture_id"]: item for item in ALL_FIXTURES}


def case(
    case_id: str,
    fixture_id: str,
    expected: dict[str, Any],
    **extra: Any,
) -> dict[str, Any]:
    item = FIXTURE_BY_ID[fixture_id]
    return {
        "id": case_id,
        "fixture_id": fixture_id,
        "direction": item["direction"],
        "mode": item["mode"],
        "expected": expected,
        **extra,
    }


def vector(suite: str, cases: list[dict[str, Any]], **extra: Any) -> dict[str, Any]:
    return {
        "schema": SCHEMA,
        "suite": suite,
        "mock": True,
        "contract_snapshot": "reports/wp1-used-contract-snapshot.sha256",
        "contract_manifest_sha256": FINAL_WP1_MANIFEST_SHA256,
        "contract_manifest_files": FINAL_WP1_MANIFEST_FILES,
        "architecture_snapshot": "reports/architecture-used-snapshot.sha256",
        "cases": cases,
        **extra,
    }


def historical_valid(state: str, outcome: str, dispatched: bool | None) -> bool:
    if state in ("accepted", "queued"):
        return outcome == "pending" and dispatched is False
    if state == "dispatched":
        return outcome == "pending" and dispatched is True
    if state == "cancel_requested":
        return outcome == "pending" and dispatched in (False, True)
    if state == "completed":
        return outcome == "completed" and dispatched is True
    if state == "failed":
        if outcome == "failed_no_effect":
            return dispatched in (False, True)
        if outcome == "partial_effect":
            return dispatched is True
        if outcome == "unknown":
            return dispatched in (True, None)
        return False
    if state in ("cancelled_before_dispatch", "timed_out_before_dispatch", "fenced"):
        return outcome == "not_dispatched" and dispatched is False
    if state == "cancelled_by_backend":
        return dispatched is True and outcome in (
            "failed_no_effect", "partial_effect", "completed", "unknown"
        )
    if state == "outcome_unknown":
        return outcome == "unknown" and dispatched in (True, None)
    raise AssertionError(state)


def historical_cases() -> list[dict[str, Any]]:
    states = [
        "accepted", "queued", "dispatched", "completed", "failed", "cancel_requested",
        "cancelled_before_dispatch", "cancelled_by_backend", "timed_out_before_dispatch",
        "fenced", "outcome_unknown",
    ]
    outcomes = ["pending", "completed", "failed_no_effect", "partial_effect", "not_dispatched", "unknown"]
    dispatch_values = [False, True, None]
    cases = []
    for state in states:
        for outcome in outcomes:
            for dispatched in dispatch_values:
                dispatch_name = "null" if dispatched is None else str(dispatched).lower()
                valid = historical_valid(state, outcome, dispatched)
                cases.append(case(
                    f"historical.{state}.{outcome}.{dispatch_name}",
                    "desktop-local-alpha",
                    {"valid": valid, "table": "wp1_historical_state_outcome_dispatch"},
                    state=state,
                    outcome=outcome,
                    was_dispatched=dispatched,
                ))
    return cases


EFFECTS = [
    "not_requested", "pending", "confirmed", "not_observed", "contradicted",
    "unknown", "unsupported",
]
DELIVERIES = [
    "not_delivered", "delivery_uncertain", "delivered_unverified",
    "delivered_verified", "unknown",
]
RETRY_KEY_MODES = ["same_key_same_payload", "same_key_different_payload", "new_key"]
RETRY_STAGES = ["before_transfer", "during_transfer", "after_transfer"]
DESTINATION_STATES = ["import_incomplete", "active", "ready"]


def effect_delivery_cases() -> list[dict[str, Any]]:
    """Final WP1 compatibility delta: 7 × 5 × 2 evidence rows."""
    cases = []
    for effect in EFFECTS:
        for delivery in DELIVERIES:
            for evidence in (False, True):
                requires_evidence = effect in {"confirmed", "not_observed", "contradicted"}
                dispatched = True
                delivery_valid = (
                    (delivery == "not_delivered" and dispatched is False)
                    or delivery == "delivery_uncertain"
                    or (
                        delivery in {"delivered_unverified", "delivered_verified"}
                        and dispatched is True
                    )
                    or delivery == "unknown"
                )
                valid = delivery_valid and (not requires_evidence or evidence) and (
                    (effect == "confirmed") == (delivery == "delivered_verified")
                )
                cases.append(case(
                    f"effect_delivery.{effect}.{delivery}.evidence_{str(evidence).lower()}",
                    "desktop-local-alpha",
                    {
                        "valid": valid,
                        "dispatched": dispatched,
                        "observation_evidence_required": requires_evidence,
                        "confirmed_iff_delivered_verified": True,
                    },
                    effect_confirmation=effect,
                    delivery_disposition=delivery,
                    observation_evidence_present=evidence,
                ))
    return cases


def retry_decision(
    delivery: str,
    key_mode: str,
    stage: str,
    destination_state: str,
) -> dict[str, Any]:
    owner = "source" if stage in {"before_transfer", "during_transfer"} else "destination"
    normative_ready_state = stage == "after_transfer" and destination_state == "ready"
    if stage == "during_transfer":
        disposition, redispatch, error = "mutation_disabled_during_transfer", False, "ownership_uncertain"
    elif stage == "after_transfer" and destination_state == "import_incomplete":
        disposition, redispatch, error = "transfer_incomplete", False, "transfer_incomplete"
    elif key_mode == "same_key_different_payload":
        disposition, redispatch, error = "idempotency_conflict", False, "idempotency_conflict"
    elif key_mode == "same_key_same_payload":
        redispatch = False
        if delivery == "not_delivered":
            disposition, error = "return_retained", None
        else:
            disposition, error = "observe_and_reconcile", None
    elif stage == "after_transfer" and destination_state == "active":
        disposition, redispatch, error = "mutation_disabled_during_transfer", False, "ownership_uncertain"
    elif delivery == "not_delivered":
        disposition, redispatch, error = "admit_new_operation", True, None
    else:
        disposition, redispatch, error = "observe_and_reconcile", False, None
    return {
        "authority_owner": owner,
        "disposition": disposition,
        "redispatch_allowed": redispatch,
        "error": error,
        "normative_ready_state": normative_ready_state,
    }


def retry_cases() -> list[dict[str, Any]]:
    """Final WP1 retry decisions: 5 × 3 × 3 × 3 rows."""
    cases = []
    for delivery in DELIVERIES:
        for key_mode in RETRY_KEY_MODES:
            for stage in RETRY_STAGES:
                for destination_state in DESTINATION_STATES:
                    cases.append(case(
                        f"retry.{delivery}.{key_mode}.{stage}.{destination_state}",
                        "desktop-local-alpha",
                        retry_decision(delivery, key_mode, stage, destination_state),
                        delivery_disposition=delivery,
                        key_mode=key_mode,
                        transfer_stage=stage,
                        destination_state=destination_state,
                    ))
    return cases


def public_bounds_cases() -> list[dict[str, Any]]:
    """Canonical WP1 public boundaries; these are mock validation expectations."""
    desktop = "desktop-local-alpha"
    rows = []
    for size, valid in ((0, False), (1048576, True), (1048577, False)):
        rows.append(case(f"bounds.request_bytes.{size}", desktop,
                         {"valid": valid, "boundary": "request_bytes", "size": size},
                         boundary="request_bytes", size=size))
    for boundary in ("text", "evidence_interpretation"):
        for size, valid in ((16384, True), (16385, False)):
            rows.append(case(f"bounds.{boundary}.{size}", desktop,
                             {"valid": valid, "boundary": boundary, "size": size},
                             boundary=boundary, size=size))
    for size, valid in ((1, True), (65536, True), (0, False), (65537, False)):
        rows.append(case(f"bounds.proof.{size}", desktop,
                         {"valid": valid, "boundary": "proof", "size": size},
                         boundary="proof", size=size))
    for boundary, valid_count, invalid_count in (
        ("collection", 1024, 1025),
        ("transfer_records", 4096, 4097),
        ("observation_nodes", 4096, 4097),
    ):
        for count, valid in ((valid_count, True), (invalid_count, False)):
            rows.append(case(f"bounds.{boundary}.{count}", desktop,
                             {"valid": valid, "boundary": boundary, "count": count},
                             boundary=boundary, count=count))
    return rows


def duplicate_parser_cases() -> list[dict[str, Any]]:
    """Six known duplicate-field parser boundaries; no real wire parser is used."""
    desktop = "desktop-local-alpha"
    return [
        case(f"parser.duplicate_known_field.{boundary}", desktop,
             {"valid": False, "reason": "duplicate_known_field", "baseline_valid": True},
             boundary=boundary, field=field, duplicate_value_identical=True)
        for boundary, field in (
            ("envelope", "request_id"), ("payload", "op"), ("request", "limit"),
            ("actor", "actor_id"), ("action", "operation_id"),
            ("transfer_record", "operation_lineage_id"),
        )
    ]


def pairing_harness_cases() -> list[dict[str, Any]]:
    remote = "computer-daemon-paired-alpha"
    specs = [
        ("pair_targetless_human", {"valid": True, "human_confirmation_required": True}),
        ("fence_ai_denied", {"valid": False, "error": "invalid_scope"}),
        ("fence_human_allowed", {"valid": True, "human_confirmation_required": True}),
        ("outer_inner_target_mismatch", {"valid": False, "error": "invalid_scope"}),
        ("outer_inner_authority_mismatch", {"valid": False, "error": "invalid_scope"}),
    ]
    return [case(f"harness.{name}", remote, expected) for name, expected in specs]


def typed_discovery_audit_cases() -> list[dict[str, Any]]:
    desktop = "desktop-local-alpha"
    cases = public_bounds_cases() + duplicate_parser_cases() + pairing_harness_cases()
    for operation, response in (
        ("discover_targets", "targets"),
        ("get_audit_summary", "audit_summary"),
    ):
        for limit in (0, 1, 100, 1024, 1025):
            cases.append(case(
                f"typed.{operation}.request_limit.{limit}", desktop,
                {"valid": 1 <= limit <= 1024, "response_operation": response},
                operation=operation, kind="request_limit", limit=limit,
            ))
        for count in (0, 1, 100, 1024, 1025):
            cases.append(case(
                f"typed.{operation}.response_count.{count}", desktop,
                {"valid": count <= 1024, "response_operation": response},
                operation=operation, kind="response_count", count=count,
            ))
    cases.extend([
        case("typed.discover_targets.duplicate_target_id", desktop,
             {"valid": False}, operation="discover_targets", kind="duplicate_target_id"),
        case("typed.discover_targets.invalid_authority_scope", desktop,
             {"valid": False}, operation="discover_targets", kind="invalid_authority_scope"),
        case("typed.get_audit_summary.invalid_audit_record", desktop,
             {"valid": False}, operation="get_audit_summary", kind="invalid_audit_record"),
        case("typed.discover_targets.unknown_field", desktop,
             {"valid": False}, operation="discover_targets", kind="unknown_field"),
        case("typed.get_audit_summary.unknown_field", desktop,
             {"valid": False}, operation="get_audit_summary", kind="unknown_field"),
    ])
    return cases


def final_semantics_cases() -> list[dict[str, Any]]:
    remote = "computer-daemon-paired-alpha"
    specs = [
        ("secret_proof.redacted_debug", "desktop-local-alpha",
         {"debug_redacted": True, "authenticated_exposure_matches": True, "secret_in_vector": False}),
        ("remote_principal.runtime_attestation_wins", remote,
         {"actor_from_runtime_evidence": True, "caller_assertion_authoritative": False, "evidence_required": True}),
        ("transfer_lineage.different_target_ids", "phone-local-alpha",
         {"same_lineage": True, "different_target_ids": True, "single_owner": True}),
        ("destination_active.retained_key_status_only", "phone-local-alpha",
         {"retained_status_allowed": True, "new_mutation_allowed": False, "redispatch_allowed": False}),
        ("missing_alias.transfer_incomplete", "phone-local-alpha",
         {"error": "transfer_incomplete", "treated_as_new_operation": False, "dispatch_allowed": False}),
        ("lost_activation_ack.durable_receipt", "phone-local-alpha",
         {"phase": "active", "durable_receipt": True, "second_activation_commit": False,
          "source_dispatch": False, "destination_new_dispatch": False}),
        ("typed_direction_d.remote_lease", remote,
         {"direction": "connected_computer", "mode": "mobile_embedded", "target_kind": "desktop_app",
          "device_id_required": False, "lease_subordinate": True, "remote_lease_id_required": True}),
        ("activation.authorization_idempotent", "phone-local-alpha",
         {"unchanged_authorization_idempotent": True, "changed_nonce_or_hash_rejected": True}),
        ("activation.status_resolves_lost_ack", "phone-local-alpha",
         {"operation": "ResolveActivationCommit", "status": "active", "second_activation_commit": False}),
        ("activation.readiness_cleanup_coverage", "phone-local-alpha",
         {"frozen_reconciled_manifest_required": True, "exact_cleanup_union_required": True,
          "missing_held_input_cleanup_rejected": True}),
        ("activation.abort_requires_proof_and_fresh_epoch", "phone-local-alpha",
         {"source_seal_proof_required": True, "fresh_source_epoch_session_claim_fence_required": True,
          "repeat_identical_abort_idempotent": True, "redispatch": False}),
        ("authenticated_transfer.validation", "phone-local-alpha",
         {"pairing_grant_orientation_checked": True, "canonical_record_manifest_hashes_checked": True,
          "exact_count_duplicates_conflicts_aliases_completeness_checked": True, "fail_closed": True}),
        ("target_scoped.peer_session", remote,
         {"target_and_authority_bound": True, "stale_generation_rejected": True,
          "phone_owned_session_accepted": False, "wrong_target_claim_fence_rejected": True}),
        ("audit.four_way_remote_attribution", remote,
         {"human_actor_and_confirmation_distinct": True, "authenticated_remote_principal_distinct": True,
          "phone_app_distinct": True, "paired_computer_distinct": True}),
        ("effect.anchor", "desktop-local-alpha",
         {"state": "completed", "outcome": "completed", "was_dispatched": True}),
        ("retry.incomplete_import_precedence", "desktop-local-alpha",
         {"stage": "after_transfer", "destination_state": "import_incomplete",
          "disposition": "transfer_incomplete", "payload_compared": False, "redispatch_allowed": False}),
        ("alias.original_hashes_and_destination_authorization", "phone-local-alpha",
         {"original_canonical_hash_immutable": True, "original_payload_hash_immutable": True,
          "durable_tuple_immutable": True, "destination_authorization_required": True}),
        ("activation.receipt_verification_no_revival", "phone-local-alpha",
         {"durable_receipt_hash_verified": True, "stale_destination_generation_rejected": True,
          "second_activation_commit": False, "source_dispatch": False, "destination_new_dispatch": False}),
    ]
    return [case(name, fixture_id, expected) for name, fixture_id, expected in specs]


def target_result_semantics_cases() -> list[dict[str, Any]]:
    fixture_id = "desktop-local-alpha"
    base = {
        "schema_version": {"major": 1, "minor": 0},
        "authority_scope": {
            "target_lineage_id": "target-lineage:desktop-local-alpha",
            "target_id": "target:desktop-local-alpha",
            "target_kind": "desktop_app",
            "deployment_mode": "desktop_installation",
            "control_direction": "local_desktop",
            "device_id": None,
            "app_id": "app:desktop-local-alpha",
            "surface_id": None,
            "origin_peer_id": None,
            "pairing_id": None,
            "remote_principal_id": None,
            "remote_session_generation": None,
        },
        "session_id": "session:desktop-alpha:1",
        "claim_id": "claim:desktop-alpha:1",
        "claim_epoch": 1,
        "fence_epoch": 7,
        "actor_id": "actor:desktop-alpha",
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
    specs: list[tuple[str, bool, dict[str, Any]]] = [
        ("valid_without_phone_device_id", True, {}),
        ("valid_independent_lease_invalidation", True, {"lease_invalidated": True}),
        ("valid_accepted_without_fabricated_times", True, {
            "state": "accepted", "outcome": "pending", "was_dispatched": False,
            "delivery_disposition": "not_delivered", "dispatched_at": None, "finished_at": None,
        }),
        ("unevidenced_confirmed", False, {"effect_confirmation": "confirmed", "delivery_disposition": "delivered_verified"}),
        ("unevidenced_not_observed", False, {"effect_confirmation": "not_observed"}),
        ("unevidenced_contradicted", False, {"effect_confirmation": "contradicted"}),
        ("evidenced_confirmed", True, {"effect_confirmation": "confirmed", "delivery_disposition": "delivered_verified", "evidence": evidence}),
        ("contradictory_confirmed_delivery", False, {"effect_confirmation": "confirmed", "evidence": evidence}),
        ("contradictory_verified_effect", False, {"delivery_disposition": "delivered_verified"}),
        ("true_dispatch_requires_time", False, {"dispatched_at": None}),
        ("dispatch_before_acceptance", False, {"dispatched_at": 9}),
        ("finish_before_dispatch", False, {"finished_at": 11}),
        ("terminal_requires_finish", False, {"finished_at": None}),
        ("nonterminal_rejects_finish", False, {"state": "dispatched", "outcome": "pending"}),
        ("unknown_requires_reconciliation", False, {
            "state": "outcome_unknown", "outcome": "unknown", "was_dispatched": None,
            "effect_confirmation": "unknown", "delivery_disposition": "unknown",
            "dispatched_at": None, "error": "outcome_unknown",
        }),
        ("valid_unknown_preserves_actual_reconciliation_time", True, {
            "state": "outcome_unknown", "outcome": "unknown", "was_dispatched": None,
            "effect_confirmation": "unknown", "delivery_disposition": "unknown",
            "dispatched_at": None, "error": "outcome_unknown", "reconciled_at": 20,
        }),
        ("reconciliation_before_finish", False, {
            "state": "outcome_unknown", "outcome": "unknown", "was_dispatched": None,
            "effect_confirmation": "unknown", "delivery_disposition": "unknown",
            "dispatched_at": None, "error": "outcome_unknown", "reconciled_at": 19,
        }),
        ("adapter_dispatch_with_uncertain_backend_delivery", True, {"delivery_disposition": "delivery_uncertain"}),
    ]
    cases = []
    for name, valid, changes in specs:
        result = copy.deepcopy(base)
        result.update(changes)
        cases.append(case(f"target_result.{name}", fixture_id, {"valid": valid}, result=result))
    return cases


def second_remediation_cases() -> list[dict[str, Any]]:
    statuses = ("not_authorized", "outcome_unknown", "committed", "aborted")
    actions = (
        "resume_source_seal", "reconcile_and_export", "resume_complete_export",
        "resume_staging_same_manifest", "retry_authorized_activation",
        "resolve_activation_commit", "revalidate_destination_before_ready",
        "destination_authority", "resume_source_only_with_proof_no_activation",
    )
    cases = []
    for status in statuses:
        for action in actions:
            for receipt_present in (False, True):
                receipt_required = status == "committed"
                valid = (
                    (status == "not_authorized" and action in {
                        "resume_source_seal", "reconcile_and_export",
                        "resume_complete_export", "resume_staging_same_manifest",
                    } and not receipt_present)
                    or (status == "outcome_unknown" and action == "resolve_activation_commit" and not receipt_present)
                    or (status == "committed" and action in {
                        "revalidate_destination_before_ready", "destination_authority",
                    } and receipt_present)
                    or (status == "aborted" and action == "resume_source_only_with_proof_no_activation" and not receipt_present)
                )
                cases.append(case(
                    f"activation_status_table.{status}.{action}.receipt_{str(receipt_present).lower()}",
                    "phone-local-alpha",
                    {"valid": valid, "status": status, "recovery_action": action, "receipt_required": receipt_required},
                    status=status, recovery_action=action, receipt_present=receipt_present,
                ))
    specs = [
        ("activation_authorization_issued_at_required", {"valid": True, "issued_at_recorded": True, "missing_issued_at_rejected": True}),
        ("activation_authorization_must_predate_source_seal", {"valid": False, "error": "invalid_request"}),
        ("activation_authorization_must_not_expire_before_manifest", {"valid": False, "error": "invalid_request"}),
        ("activation_authorization_must_postdate_source_epoch", {"valid": False, "error": "invalid_request"}),
        ("activation_authorization_unchanged_idempotent", {"valid": True, "changed_authorization_rejected": True}),
        ("activation_receipt_core_rejects_predating_authorization", {"valid": False, "error": "invalid_request"}),
        ("activation_receipt_peer_rejects_stale_destination_generation", {"valid": False, "error": "stale_session"}),
        ("activation_receipt_wire_rejects_predating_authorization", {"valid": False, "error": "invalid_request"}),
        ("activation_lost_ack_retry_exact_no_second_commit", {"valid": True, "second_activation_commit": False, "source_dispatch": False, "destination_new_dispatch": False}),
        ("activation_lost_ack_changed_retry_conflict", {"valid": False, "error": "idempotency_conflict", "second_activation_commit": False}),
        ("activation_status_derived_from_durable_receipt", {"valid": True, "status": "committed", "second_activation_commit": False}),
        ("lease_renewal_rejects_observation_before_issuance", {"valid": False, "error": "invalid_request"}),
        ("lease_renewal_accepts_observation_at_issuance", {"valid": True, "new_expiry": 110}),
        ("lease_renewal_extends_prior_expiry", {"valid": True, "new_expiry": 130}),
        ("lease_renewal_rejects_observation_at_or_after_expiry", {"valid": False, "error": "invalid_request"}),
        ("target_fence_normal_does_not_require_emergency_policy_or_capability", {"valid": True, "emergency": False}),
        ("target_fence_emergency_rejects_normal_policy", {"valid": False, "error": "permission_denied"}),
        ("target_fence_emergency_rejects_missing_capability", {"valid": False, "error": "unsupported_capability"}),
        ("target_fence_emergency_accepts_policy_and_capability", {"valid": True, "emergency": True}),
        ("target_fence_rejects_wrong_authority_scope", {"valid": False, "error": "permission_denied"}),
        ("target_fence_rejects_stale_target_session_generation", {"valid": False, "error": "stale_session"}),
    ]
    cases.extend(case(f"second_remediation.{name}", "phone-local-alpha", expected) for name, expected in specs)
    return cases


def authority_cases() -> list[dict[str, Any]]:
    desktop = "desktop-local-alpha"
    phone = "phone-connected-alpha"
    specs = [
        ("claim_race", desktop, {"winner_count": 1, "loser_count": 1, "dispatch_allowed": False}),
        ("stale_claim", desktop, {"error": "stale_claim", "dispatch_allowed": False}),
        ("stale_session", desktop, {"error": "stale_session", "dispatch_allowed": False}),
        ("stale_fence", desktop, {"error": "stale_fence", "dispatch_allowed": False}),
        ("stale_surface", desktop, {"error": "stale_reference", "dispatch_allowed": False}),
        ("lease_expired", desktop, {"error": "lease_expired", "dispatch_allowed": False}),
        ("claim_safety_margin", desktop, {"error": "ownership_uncertain", "dispatch_allowed": False}),
        ("backend_exclusivity_missing", desktop, {"error": "ownership_uncertain", "dispatch_allowed": False}),
        ("pairing_replay", phone, {"error": "permission_denied", "dispatch_allowed": False}),
        ("pairing_revocation", phone, {"error": "permission_denied", "dispatch_allowed": False}),
        ("pairing_role_downgrade", phone, {"role": "read_only", "prior_grant_retained": False}),
        ("queue_serialization", desktop, {"order": ["op:first", "op:second"], "max_in_flight": 1}),
        ("same_user_denial", desktop, {"granted": False, "human_authority": False}),
        ("emergency_fence", desktop, {"fence_advanced": True, "human_authority": False}),
        ("emergency_fence_ledger_outage", desktop, {"fence_advanced": True, "queued_removed": True, "journaled": True, "redispatch": False}),
        ("recovery_with_unreconciled_queue", desktop, {"error": "ownership_uncertain", "queue_preserved": True, "dispatch_allowed": False}),
        ("capability_demotion", desktop, {"historical_evidence_retained": True, "new_mutation": "degraded"}),
        ("audit_unavailable", desktop, {"error": "audit_unavailable", "mutation_admitted": False}),
        ("fence_journal_unavailable", desktop, {"error": "fence_journal_unavailable", "fence_acknowledged": False}),
    ]
    return [case(name, fixture_id, expected) for name, fixture_id, expected in specs]


def idempotency_scenario_cases() -> list[dict[str, Any]]:
    desktop = "desktop-local-alpha"
    specs = [
        ("restart_retained_terminal", {"return": "retained_terminal", "redispatch": False}),
        ("handoff_retained_terminal", {"return": "retained_terminal", "redispatch": False}),
        ("reconnect_retained_terminal", {"return": "retained_terminal", "redispatch": False}),
        ("restart_retained_in_progress", {"return": "retained_in_progress", "redispatch": False}),
        ("restart_terminalizes_undispatched", {"state": "failed", "outcome": "failed_no_effect", "was_dispatched": False, "redispatch": False}),
        ("fence_terminalizes_queued", {"state": "fenced", "outcome": "not_dispatched", "was_dispatched": False, "redispatch": False}),
        ("same_key_different_hash", {"error": "idempotency_conflict", "redispatch": False}),
        ("ledger_outage", {"error": "ledger_unavailable", "fallback_ledger": False}),
        ("ledger_corruption", {"error": "ledger_corrupt", "reset": False}),
        ("unknown_after_restart", {"state": "outcome_unknown", "redispatch": False}),
        ("reconciled_at_preserved", {"finished_at_fabricated": False, "reconciled_at_required": True}),
        ("retention_minimum", {"minimum_retention_ms": 86400000}),
    ]
    return [case(name, desktop, expected) for name, expected in specs]


def observation_cases() -> list[dict[str, Any]]:
    desktop = "desktop-local-alpha"
    specs = [
        ("frame_credit_grant", {"credits": 2, "generation": 2, "valid": True}),
        ("frame_credit_zero", {"valid": False, "error": "invalid_request"}),
        ("frame_credit_stale_generation", {"valid": False, "error": "invalid_request"}),
        ("frame_backpressure_credit_exhausted", {"delivered": False, "drop_reason": "credit_exhausted"}),
        ("frame_backpressure_newest", {"delivered_sequences": [3], "dropped_sequences": [1, 2]}),
        ("frame_drop_ranges_exact", {"valid": True, "ranges": [[1, 2], [4, 5]]}),
        ("frame_drop_ranges_overlap", {"valid": False, "error": "invalid_request"}),
        ("tree_invalidation", {"reference_valid_after": False, "error": "stale_reference"}),
        ("tree_stale_revision", {"valid": False, "error": "stale_reference"}),
        ("tree_cross_device_reference", {"valid": False, "error": "stale_reference"}),
        ("condition_wait_pending", {"result": "pending"}),
        ("condition_wait_ready", {"result": "ready"}),
        ("condition_wait_timeout", {"result": "timeout"}),
        ("condition_wait_cancelled", {"result": "cancelled"}),
        ("effect_confirmation_pending", {"effect_confirmation": "pending", "delivery_disposition": "delivered_unverified"}),
        ("effect_confirmation_confirmed", {"effect_confirmation": "confirmed", "delivery_disposition": "delivered_verified"}),
        ("effect_confirmation_survives_uncertain_delivery", {"effect_confirmation": "confirmed", "delivery_disposition": "delivery_uncertain", "evidence_retained": True}),
        ("effect_confirmation_contradicted", {"effect_confirmation": "contradicted", "blind_replay": False}),
        ("effect_confirmation_unsupported", {"effect_confirmation": "unsupported", "capability_degraded": True}),
    ]
    return [case(name, desktop, expected) for name, expected in specs]


def delivery_cases() -> list[dict[str, Any]]:
    desktop = "desktop-local-alpha"
    cases = []
    deliveries = ["not_delivered", "delivery_uncertain", "delivered_unverified", "delivered_verified", "unknown"]
    for delivery in deliveries:
        cases.append(case(
            f"delivery.{delivery}", desktop,
            {
                "delivery_disposition": delivery,
                "blind_replay_allowed": delivery == "not_delivered",
                "same_key_behavior": "retry_after_fresh_authority" if delivery == "not_delivered" else "retained_result_no_redispatch",
            },
        ))
    cleanups = ["confirmed", "not_confirmed", "unsupported", "unknown"]
    for cleanup in cleanups:
        cases.append(case(
            f"held_input.{cleanup}", desktop,
            {
                "held_input_cleanup": cleanup,
                "capability_degraded": cleanup != "confirmed",
                "new_mutation_allowed": cleanup == "confirmed",
            },
        ))
    specs = [
        ("cancel_before_dispatch", {"state": "cancelled_before_dispatch", "was_dispatched": False, "delivery_disposition": "not_delivered"}),
        ("cancel_after_dispatch", {"state": "cancel_requested", "was_dispatched": True, "delivery_disposition": "delivered_unverified"}),
        ("timeout_before_dispatch", {"state": "timed_out_before_dispatch", "was_dispatched": False, "delivery_disposition": "not_delivered"}),
        ("timeout_after_dispatch", {"state": "outcome_unknown", "was_dispatched": None, "delivery_disposition": "unknown"}),
        ("unknown_outcome_retained", {"state": "outcome_unknown", "redispatch": False}),
        ("blind_replay_rejected", {"accepted": False, "required_action": "observe_or_reconcile"}),
        ("cancellation_unsupported", {"error": "cancellation_unsupported", "held_input_cleanup": "unsupported"}),
    ]
    cases.extend(case(name, desktop, expected) for name, expected in specs)
    return cases


def human_policy_cases() -> list[dict[str, Any]]:
    desktop = "desktop-local-alpha"
    specs = [
        ("credential_valid", {"accepted": True, "nonce_consumed": True}),
        ("credential_replay", {"error": "human_credential_replayed", "accepted": False}),
        ("credential_wrong_scope", {"error": "human_credential_wrong_scope", "accepted": False}),
        ("credential_wrong_action_scope", {"error": "human_credential_wrong_scope", "accepted": False, "nonce_consumed": False}),
        ("credential_expired", {"error": "human_credential_invalid", "accepted": False}),
        ("credential_broker_unavailable", {"error": "broker_unavailable", "accepted": False}),
        ("same_user_denial", {"human_authority": False, "error": "permission_denied"}),
        ("emergency_fence_only", {"human_authority": False, "fence_advanced": True}),
        ("fence_before_grant", {"ordering_valid": True}),
        ("grant_scope_preserved", {"scope_expanded": False}),
    ]
    cases = [case(name, desktop, expected) for name, expected in specs]
    for mode in MODES:
        for code, (direction, default_mode) in DIRECTIONS.items():
            fixture_id = {
                "A": "desktop-local-alpha", "B": "phone-connected-alpha",
                "C": "phone-local-alpha", "D": "computer-daemon-paired-alpha",
            }[code]
            cases.append(case(
                f"sensitive_policy_parity.{mode}.{code}", fixture_id,
                {"local_remote_decisions_equal": True, "human_confirmation_required": True},
                tested_mode=mode,
                policy="require_human_grant",
                actor_class="ai_or_untrusted_same_user",
                sensitive=True,
            ))
    return cases


TRANSFER_BOUNDARIES = [
    ("before_request", None),
    ("after_request", "requested"),
    ("after_source_sealed", "source_sealed"),
    ("after_reconciled", "reconciled"),
    ("after_exported", "exported"),
    ("after_staged", "staged"),
    ("after_commit_authorized", "commit_authorized"),
    ("before_activation", "exported"),
    ("after_activation_before_ack", "active"),
    ("after_ack_before_ready", "active"),
    ("after_ready_before_completed", "ready"),
]


def transfer_cases(direction: str, fixture_id: str) -> list[dict[str, Any]]:
    source = "host_claim_authority" if direction == "host_to_phone" else "phone_resident_authority"
    destination = "phone_resident_authority" if direction == "host_to_phone" else "host_claim_authority"
    lineage = f"target-lineage:{direction}"
    source_target = f"target:{direction}:source"
    destination_target = f"target:{direction}:destination"
    lineage_fields = {
        "target_lineage_id": lineage,
        "source_target_id": source_target,
        "destination_target_id": destination_target,
    }
    cases = []
    for boundary, phase in TRANSFER_BOUNDARIES:
        activated = boundary in (
            "after_activation_before_ack", "after_ack_before_ready", "after_ready_before_completed"
        )
        cases.append(case(
            f"transfer.{direction}.crash.{boundary}", fixture_id,
            {
                "phase": phase,
                "current_owner": destination if activated else source,
                "dispatch_allowed": boundary in ("before_request", "after_request"),
                "redispatch": False,
                "recovery": (
                    "destination_retained_key_status_only_until_fresh_authority"
                    if activated
                    else "source_remains_owner" if boundary in ("before_request", "after_request")
                    else "source_sealed_reconcile_then_resume_or_abort_with_proof"
                ),
            },
            boundary=boundary,
            **lineage_fields,
        ))
    for fault in ["truncated", "corrupt", "unauthenticated", "missing_record", "duplicate_record"]:
        result = "transfer_rejected" if fault == "unauthenticated" else "transfer_incomplete"
        cases.append(case(
            f"transfer.{direction}.import.{fault}", fixture_id,
            {"result": result, "fail_closed": True, "dispatch_allowed": False},
            import_fault=fault,
            **lineage_fields,
        ))
    specs = [
        ("same_key_terminal", {"return": "retained_terminal", "redispatch": False}),
        ("same_key_in_progress", {"return": "retained_in_progress", "redispatch": False}),
        ("same_key_unknown", {"return": "retained_unknown", "redispatch": False}),
        ("same_key_different_payload", {"error": "idempotency_conflict", "redispatch": False}),
        ("dispatch_alias_before_effect", {"durable_alias_required": True, "effect_before_alias_allowed": False}),
        ("retained_result_integrity", {"result_hashed": True, "tampering_rejected": True}),
        ("retained_lookup_tampering", {"error": "integrity_failure", "fail_closed": True}),
        ("abort_recovery_requires_proof", {"proof_required": True, "reconciled_required": True, "redispatch": False}),
        ("source_restart", {"owner_preserved": True, "redispatch": False}),
        ("destination_restart", {"single_owner_preserved": True, "redispatch": False}),
        ("stable_lineage_different_targets", {"same_lineage": True, "different_target_ids": True, "single_owner": True}),
        ("destination_active_retained_only", {"retained_key_status_allowed": True, "new_mutation_allowed": False, "redispatch_allowed": False}),
        ("lost_activation_ack", {"phase": "active", "owner": destination, "durable_receipt": True, "second_activation_commit": False, "source_dispatch": False, "destination_new_dispatch": False}),
        ("resolve_lost_activation_ack", {"phase": "active", "durable_receipt": True, "second_activation_commit": False, "activation_acknowledged": True, "source_dispatch": False, "destination_new_dispatch": False}),
        ("incomplete_reconciliation", {"result": "transfer_incomplete", "dispatch_allowed": False}),
        ("missing_alias", {"error": "transfer_incomplete", "result": "transfer_incomplete", "treated_as_new_operation": False, "dispatch_allowed": False}),
        ("unknown_preservation", {"state": "outcome_unknown", "outcome": "unknown", "redispatch": False}),
        ("retained_result_return", {"return": "retained_terminal", "operation_id_preserved": True}),
        ("source_after_transfer", {"return": "authority_transferred", "source_dispatch": False}),
        ("destination_alias_retained", {"return": "retained_terminal", "original_payload_hash_matched": True, "redispatch": False}),
        ("destination_alias_unknown", {"return": "observe_and_reconcile", "error": None, "original_payload_hash_matched": True, "redispatch": False}),
        ("destination_alias_conflict", {"error": "idempotency_conflict", "import_complete": True, "redispatch": False}),
        ("activation_authorize_commit", {"authorization_required": True, "one_time_commit": True, "repeat_identical_commit_idempotent": True}),
        ("activation_ready", {"frozen_reconciled_manifest_required": True, "exact_required_input_cleanup_coverage": True}),
        ("activation_abort", {"source_seal_proof_required": True, "fresh_source_epoch_session_claim_fence_required": True, "redispatch": False}),
        ("authenticated_import", {"pairing_grant_orientation_integrity_count_duplicates_aliases_completeness_checked": True, "fail_closed": True, "dispatch_allowed": False}),
    ]
    for name, expected in specs:
        cases.append(case(
            f"transfer.{direction}.{name}", fixture_id, expected, **lineage_fields,
        ))
    return cases


def parity_cases() -> list[dict[str, Any]]:
    cases = []
    for mode in MODES:
        for code, (direction, _) in DIRECTIONS.items():
            fixture_id = {
                "A": "desktop-local-alpha", "B": "phone-connected-alpha",
                "C": "phone-local-alpha", "D": "computer-daemon-paired-alpha",
            }[code]
            for payload in ["operation", "error", "result", "audit"]:
                group = f"parity.{mode}.{code}.{payload}"
                for interface in INTERFACES:
                    cases.append({
                        "id": f"{group}.{interface}",
                        "fixture_id": fixture_id,
                        "direction": direction,
                        "mode": mode,
                        "interface": interface,
                        "payload_kind": payload,
                        "parity_group": group,
                        "expected": {
                            "mock": True,
                            "semantic_payload_equal": True,
                            "semantic_digest_equal": True,
                            "real_transport_calls": 0,
                            "native_api_calls": 0,
                        },
                    })
    return cases


def isolation_cases() -> list[dict[str, Any]]:
    specs = [
        ("cross_target.desktop_to_phone", "desktop-local-alpha", "phone-connected-alpha", "target", "permission_denied"),
        ("cross_target.phone_to_desktop", "phone-connected-alpha", "desktop-local-alpha", "target", "permission_denied"),
        ("cross_target.desktop_alpha_beta", "desktop-local-alpha", "desktop-local-beta", "target", "permission_denied"),
        ("cross_device.phone_connected_alpha_beta", "phone-connected-alpha", "phone-connected-beta", "device", "permission_denied"),
        ("cross_target.phone_local_alpha_beta", "phone-local-alpha", "phone-local-beta", "target", "permission_denied"),
        ("cross_target.paired_computer_alpha_beta", "computer-daemon-paired-alpha", "computer-daemon-paired-beta", "target", "permission_denied"),
        ("cross_authority.host_to_phone_resident", "desktop-local-alpha", "phone-local-alpha", "authority", "permission_denied"),
        ("cross_authority.phone_resident_to_host", "phone-local-alpha", "desktop-local-alpha", "authority", "permission_denied"),
        ("cross_pairing.alpha_to_beta", "phone-connected-alpha", "phone-connected-beta", "pairing", "permission_denied"),
        ("cross_pairing.remote_alpha_to_beta", "computer-daemon-paired-alpha", "computer-daemon-paired-beta", "pairing", "permission_denied"),
        ("cross_surface.desktop_to_phone", "desktop-local-alpha", "phone-connected-alpha", "surface", "stale_reference"),
        ("cross_surface.phone_local_to_connected", "phone-local-alpha", "phone-connected-alpha", "surface", "stale_reference"),
        ("cross_ledger.desktop_to_phone", "desktop-local-alpha", "phone-connected-alpha", "ledger", "permission_denied"),
        ("cross_ledger.phone_to_paired_computer", "phone-local-alpha", "computer-daemon-paired-alpha", "ledger", "permission_denied"),
        ("cross_interface.mcp_to_cli_fixture", "desktop-local-alpha", "desktop-local-beta", "interface", "permission_denied"),
        ("cross_interface.skill_to_script_fixture", "phone-connected-alpha", "phone-connected-beta", "interface", "permission_denied"),
        ("cross_interface.sdk_to_mcp_fixture", "computer-daemon-paired-alpha", "computer-daemon-paired-beta", "interface", "permission_denied"),
        ("cross_mode.desktop_installation_to_mobile_embedded", "desktop-local-alpha", "phone-local-alpha", "mode", "permission_denied"),
        ("cross_mode.mobile_embedded_to_desktop_installation", "phone-local-alpha", "desktop-local-alpha", "mode", "permission_denied"),
        ("wp4b_endpoint_owner_sentinel", "computer-daemon-paired-alpha", "computer-daemon-paired-beta", "endpoint_owner", "permission_denied"),
    ]
    return [
        case(name, source, {"error": error, "dispatch_allowed": False, "ledger_read_allowed": False},
             target_fixture_id=target, isolation_axis=axis)
        for name, source, target, axis, error in specs
    ]


def version_cases() -> list[dict[str, Any]]:
    desktop = "desktop-local-alpha"
    specs = [
        ("same_major_overlap", {"negotiated": {"major": 1, "minor": 3}, "silent_fallback": False}),
        ("same_major_inclusive_boundary", {"negotiated": {"major": 1, "minor": 2}, "silent_fallback": False}),
        ("same_major_no_overlap", {"error": "protocol_version_incompatible", "silent_fallback": False}),
        ("major_mismatch", {"error": "protocol_version_incompatible", "silent_fallback": False}),
        ("current_exact", {"negotiated": {"major": 1, "minor": 0}}),
        ("capability_revision_disagreement", {"error": "capability_unavailable", "fail_closed": True}),
        ("capability_missing", {"error": "capability_unavailable", "fail_closed": True}),
        ("capability_demoted", {"availability": "degraded", "historical_evidence_retained": True}),
        ("capability_unsupported", {"error": "unsupported_capability", "fail_closed": True}),
        ("version_mismatch_envelope", {"error": "protocol_version_mismatch", "fail_closed": True}),
    ]
    return [case(name, desktop, expected) for name, expected in specs]


def remote_cases() -> list[dict[str, Any]]:
    remote = "computer-daemon-paired-alpha"
    specs = [
        ("phone_direct_dispatch_denied", {"error": "permission_denied", "dispatch_allowed": False}),
        ("computer_daemon_dispatch_allowed", {"allowed": True, "sole_desktop_authority": True}),
        ("wp4b_endpoint_owner", {"endpoint_owner": "wp4b", "session_owner": "wp4b"}),
        ("remote_lease_expiry", {"error": "lease_expired", "dispatch_allowed": False}),
        ("remote_fence", {"fence_epoch": 2, "old_lease_valid": False}),
        ("remote_reconnect", {"fresh_lease_required": True, "old_lease_revived": False}),
        ("remote_pairing_revocation", {"error": "permission_denied", "dispatch_allowed": False}),
        ("remote_role_downgrade", {"role": "read_only", "dispatch_allowed": False}),
        ("remote_session_owner_sentinel", {"expected_owner": "wp4b", "phone_owned_session_accepted": False}),
        ("remote_unknown_outcome", {"state": "outcome_unknown", "blind_replay": False}),
    ]
    return [case(name, remote, expected) for name, expected in specs]


def audit_cases() -> list[dict[str, Any]]:
    remote = "computer-daemon-paired-alpha"
    desktop = "desktop-local-alpha"
    specs = [
        ("redacted_operation_audit", desktop, {"contains_sensitive_marker": False, "raw_action_parameters": False}),
        ("redacted_input_text", desktop, {"contains_sensitive_marker": False, "text": "redacted"}),
        ("redacted_frame_audit", desktop, {"contains_sensitive_marker": False, "frame_bytes": False}),
        ("append_only_sequence", desktop, {"sequence_monotonic": True, "mutation_allowed": False}),
        ("audit_sink_unavailable", desktop, {"mutation_admitted": False, "error": "audit_unavailable"}),
        ("audit_sink_corrupt", desktop, {"mutation_admitted": False, "reset": False}),
        ("fence_journal_only", desktop, {"admission": "fence_journal_only", "human_authority": False}),
        ("fence_journal_unavailable", desktop, {"admission": "denied", "fence_acknowledged": False}),
        ("four_way_remote_attribution", remote, {"phone_actor": True, "phone_app": True, "paired_computer": True, "human": True}),
        ("remote_audit_correlation", remote, {"event_id_sequence_timestamp_match": True}),
        ("capability_demotion_audit", desktop, {"historical_evidence_retained": True}),
        ("held_input_cleanup_audit", desktop, {"cleanup_recorded": True, "capability_degraded": True}),
        ("restart_audited", desktop, {"backend_restart_recorded": True, "mutation_before_audit": False}),
        ("recovery_decision_audited", desktop, {"recovery_decision_recorded": True, "decision": "ready"}),
        ("local_actor_attribution", desktop, {"local_actor_recorded": True, "human_authority_inferred": False}),
    ]
    return [case(name, fixture_id, expected) for name, fixture_id, expected in specs]


def write_json(path: Path, value: Any) -> None:
    path.write_text(json.dumps(value, indent=2, sort_keys=True) + "\n", encoding="utf-8")


def sha256(path: Path) -> str:
    return hashlib.sha256(path.read_bytes()).hexdigest()


def main() -> None:
    FIXTURES.mkdir(parents=True, exist_ok=True)
    VECTORS.mkdir(parents=True, exist_ok=True)

    fixture_hashes: dict[str, str] = {}
    for name, fixtures in FIXTURE_GROUPS.items():
        path = FIXTURES / f"{name}.json"
        write_json(path, {
            "schema": FIXTURE_SCHEMA,
            "fixture_set": name,
            "mock": True,
            "fixtures": fixtures,
        })
        fixture_hashes[f"fixtures/{name}.json"] = sha256(path)

    suites: dict[str, list[dict[str, Any]]] = {
        "01-fixtures": [
            case(f"fixture.{item['fixture_id']}", item["fixture_id"], {
                "valid": True,
                "mock": True,
                "isolated_namespace": True,
            })
            for item in ALL_FIXTURES
        ],
        "02-authority-lifecycle": authority_cases(),
        "03-idempotency-retry": historical_cases() + effect_delivery_cases() + retry_cases() + idempotency_scenario_cases(),
        "04-observation": observation_cases(),
        "05-delivery-results": delivery_cases(),
        "06-human-policy": human_policy_cases(),
        "07-transfer-host-to-phone": transfer_cases("host_to_phone", "phone-local-alpha"),
        "08-transfer-phone-to-host": transfer_cases("phone_to_host", "computer-daemon-paired-alpha"),
        "09-harness-parity": parity_cases(),
        "10-isolation-sentinels": isolation_cases(),
        "11-version-capability": version_cases(),
        "12-remote-lease-fence": remote_cases(),
        "13-audit-privacy": audit_cases(),
        "14-final-contract-semantics": typed_discovery_audit_cases() + final_semantics_cases(),
        "15-target-result-and-remediation": target_result_semantics_cases() + second_remediation_cases(),
    }

    vector_hashes: dict[str, str] = {}
    for suite, cases in suites.items():
        path = VECTORS / f"{suite}.json"
        write_json(path, vector(suite, cases))
        vector_hashes[f"vectors/{suite}.json"] = sha256(path)

    write_json(VECTORS / "manifest.json", {
        "schema": "mgo.conformance.vector-manifest.v1",
        "mock": True,
        "generator": "tools/generate_vectors.py",
        "contract_manifest_sha256": FINAL_WP1_MANIFEST_SHA256,
        "contract_manifest_files": FINAL_WP1_MANIFEST_FILES,
        "files": dict(sorted(vector_hashes.items())),
        "fixtures": dict(sorted(fixture_hashes.items())),
        "counts": {
            "vector_files": len(vector_hashes),
            "fixture_files": len(fixture_hashes),
            "cases": sum(len(cases) for cases in suites.values()),
            "historical_taxonomy_rows": 198,
            "effect_delivery_evidence_rows": 70,
            "retry_rows": 135,
            "normative_ready_retry_rows": 15,
            "recovery_retry_rows": 120,
            "typed_operation_rows": 25,
            "target_result_semantic_rows": 18,
            "activation_status_table_rows": 72,
            "second_remediation_rows": 21,
        },
    })


if __name__ == "__main__":
    main()
