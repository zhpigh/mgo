#!/usr/bin/env python3
"""Lightweight deterministic validation for WP2 mock conformance vectors.

Run with `python3 -I tools/check_vectors.py`. Standard library only; no Cargo,
network, device, credential, native API, or external service is used.
"""

from __future__ import annotations

import hashlib
import json
import re
from collections import Counter, defaultdict
from pathlib import Path
from typing import Any

ROOT = Path(__file__).resolve().parents[1]
VECTORS = ROOT / "vectors"
FIXTURES = ROOT / "fixtures"
SRC = ROOT / "src"
SCHEMA = "mgo.conformance.vector.v1"
FIXTURE_SCHEMA = "mgo.conformance.fixture-set.v1"
MANIFEST_SCHEMA = "mgo.conformance.vector-manifest.v1"
FINAL_WP1_MANIFEST_SHA256 = "3a0a0871fdeaccb96c780c75a5f943b0575af9e543016abe61580977bd848482"
FINAL_WP1_MANIFEST_FILES = 174
EXPECTED_CASES = 976
ARCHITECTURE_SHA256 = "c3737d259976c0c79e1aff7fd144d1b1ae00c0e92ae6b4403473344e6fccc2cf"
WORK_PACKAGES_SHA256 = "a5f2d349dbb0a9b5e59b1044ed5c2b0584162f1a35c2cddaea32ebe44bcf8fe5"

EXPECTED_SUITES = {
    "01-fixtures", "02-authority-lifecycle", "03-idempotency-retry",
    "04-observation", "05-delivery-results", "06-human-policy",
    "07-transfer-host-to-phone", "08-transfer-phone-to-host",
    "09-harness-parity", "10-isolation-sentinels", "11-version-capability",
    "12-remote-lease-fence", "13-audit-privacy", "14-final-contract-semantics",
    "15-target-result-and-remediation",
}
EXPECTED_FIXTURE_SETS = {
    "desktop-local", "connected-phone", "phone-local", "paired-computer-daemon",
}
INTERFACES = {"mcp", "cli", "skill", "script", "sdk_api"}
DIRECTIONS = {"local_desktop", "connected_phone", "local_phone", "connected_computer"}
TARGET_SCOPES = {
    "local_desktop": ("desktop_app", "desktop_installation"),
    "connected_phone": ("connected_phone", "desktop_installation"),
    "local_phone": ("phone_app_surface", "mobile_embedded"),
    "connected_computer": ("desktop_app", "mobile_embedded"),
}


def fail(message: str) -> None:
    raise AssertionError(message)


def require(condition: bool, message: str) -> None:
    if not condition:
        fail(message)


def load_json(path: Path) -> Any:
    try:
        return json.loads(path.read_text(encoding="utf-8"))
    except (OSError, json.JSONDecodeError) as exc:
        fail(f"cannot parse {path.relative_to(ROOT)}: {exc}")


def sha256(path: Path) -> str:
    return hashlib.sha256(path.read_bytes()).hexdigest()


def strip_rust_comments(text: str) -> str:
    """Remove comments while preserving strings well enough for token scans."""
    pattern = re.compile(
        r'//[^\n]*|/\*.*?\*/|"(?:\\.|[^"\\])*"|\'(?:\\.|[^\'\\])*\'',
        re.DOTALL,
    )
    return pattern.sub(lambda match: " " if match.group(0).startswith(("//", "/*")) else match.group(0), text)


def validate_fixtures() -> tuple[dict[str, dict[str, Any]], int]:
    paths = sorted(FIXTURES.glob("*.json"))
    require(len(paths) == 4, f"expected 4 fixture files, found {len(paths)}")
    fixtures: dict[str, dict[str, Any]] = {}
    sets: set[str] = set()
    for path in paths:
        document = load_json(path)
        require(document.get("schema") == FIXTURE_SCHEMA, f"bad fixture schema: {path.name}")
        require(document.get("mock") is True, f"fixture set lacks mock marker: {path.name}")
        require(document.get("fixture_set") in EXPECTED_FIXTURE_SETS, f"bad fixture set: {path.name}")
        require(document["fixture_set"] not in sets, f"duplicate fixture set: {path.name}")
        sets.add(document["fixture_set"])
        entries = document.get("fixtures")
        require(isinstance(entries, list) and len(entries) == 2, f"{path.name} must contain two fixtures")
        for item in entries:
            fixture_id = item.get("fixture_id")
            require(isinstance(fixture_id, str) and fixture_id, f"fixture id missing in {path.name}")
            require(fixture_id not in fixtures, f"duplicate fixture id: {fixture_id}")
            require(item.get("mock") is True, f"fixture lacks mock marker: {fixture_id}")
            for field in (
                "target_id", "target_lineage_id", "target_kind", "direction", "mode",
                "authority_kind", "authority_scope", "session_id", "surface_id", "actor_id",
                "queue_namespace", "ledger_namespace",
            ):
                require(isinstance(item.get(field), str) and item[field], f"{fixture_id}: missing {field}")
            require(item["direction"] in DIRECTIONS, f"{fixture_id}: bad direction")
            expected_kind, expected_mode = TARGET_SCOPES[item["direction"]]
            require((item["target_kind"], item["mode"]) == (expected_kind, expected_mode),
                    f"{fixture_id}: target scope does not match direction")
            if item["direction"] == "connected_phone":
                require(isinstance(item.get("device_id"), str) and item["device_id"], f"{fixture_id}: stable device identity required")
                require(item.get("app_id") is None, f"{fixture_id}: connected phone must not invent app identity")
            else:
                require(item.get("device_id") is None, f"{fixture_id}: only connected phone may carry device identity")
                require(isinstance(item.get("app_id"), str) and item["app_id"], f"{fixture_id}: app identity required")
            if item["direction"] == "local_phone":
                require(isinstance(item.get("target_surface_id"), str) and item["target_surface_id"], f"{fixture_id}: target surface required")
            else:
                require(item.get("target_surface_id") is None, f"{fixture_id}: unexpected target surface identity")
            for field in ("target_id", "target_lineage_id", "authority_scope", "session_id", "surface_id", "actor_id", "queue_namespace", "ledger_namespace"):
                require(sum(other[field] == item[field] for other in fixtures.values()) == 0, f"{fixture_id}: non-isolated {field}")
            if item["direction"] == "connected_computer":
                require(item.get("peer_endpoint_owner") == "wp4b", f"{fixture_id}: WP4b endpoint owner required")
                require(isinstance(item.get("desktop_authority"), str) and item["desktop_authority"].startswith("computer-daemon:"), f"{fixture_id}: computer daemon authority required")
                require(isinstance(item.get("pairing_id"), str) and item["pairing_id"], f"{fixture_id}: pairing required")
            fixtures[fixture_id] = item
    require(sets == EXPECTED_FIXTURE_SETS, f"fixture sets mismatch: {sorted(sets)}")
    require({item["direction"] for item in fixtures.values()} == DIRECTIONS, "fixtures do not cover all four directions")
    require(len(fixtures) == 8, "expected eight independent fixtures")
    return fixtures, len(paths)


def validate_vectors(fixtures: dict[str, dict[str, Any]]) -> tuple[dict[str, dict[str, Any]], int]:
    paths = sorted(path for path in VECTORS.glob("*.json") if path.name != "manifest.json")
    require(len(paths) == len(EXPECTED_SUITES), f"expected {len(EXPECTED_SUITES)} vector files, found {len(paths)}")
    suites: dict[str, dict[str, Any]] = {}
    case_count = 0
    for path in paths:
        document = load_json(path)
        require(document.get("schema") == SCHEMA, f"bad vector schema: {path.name}")
        require(document.get("mock") is True, f"vector lacks mock marker: {path.name}")
        suite = document.get("suite")
        require(isinstance(suite, str) and suite, f"suite missing: {path.name}")
        require(suite in EXPECTED_SUITES, f"unexpected suite: {suite}")
        require(suite not in suites, f"duplicate suite: {suite}")
        require(document.get("contract_snapshot") == "reports/wp1-used-contract-snapshot.sha256", f"{suite}: missing WP1 snapshot reference")
        require(document.get("contract_manifest_sha256") == FINAL_WP1_MANIFEST_SHA256, f"{suite}: wrong final WP1 manifest hash")
        require(document.get("contract_manifest_files") == FINAL_WP1_MANIFEST_FILES, f"{suite}: wrong final WP1 manifest file count")
        require(document.get("architecture_snapshot") == "reports/architecture-used-snapshot.sha256", f"{suite}: missing architecture snapshot reference")
        cases = document.get("cases")
        require(isinstance(cases, list) and cases, f"{suite}: cases must be a non-empty array")
        ids: set[str] = set()
        for entry in cases:
            require(isinstance(entry, dict), f"{suite}: case must be object")
            case_id = entry.get("id")
            require(isinstance(case_id, str) and case_id, f"{suite}: case id missing")
            require(case_id not in ids, f"{suite}: duplicate case id {case_id}")
            ids.add(case_id)
            fixture_id = entry.get("fixture_id")
            require(fixture_id in fixtures, f"{suite}/{case_id}: unknown fixture {fixture_id}")
            require(entry.get("mock", True) is not False, f"{suite}/{case_id}: mock marker disabled")
            require(isinstance(entry.get("expected"), dict), f"{suite}/{case_id}: expected object required")
            if entry.get("direction") is not None:
                require(entry["direction"] == fixtures[fixture_id]["direction"], f"{suite}/{case_id}: direction mismatch")
            if entry.get("mode") is not None:
                # The parity matrix deliberately invokes every direction in both
                # deployment modes; all other vectors must match their fixture.
                if suite != "09-harness-parity":
                    require(entry["mode"] == fixtures[fixture_id]["mode"], f"{suite}/{case_id}: mode mismatch")
        suites[suite] = document
        case_count += len(cases)
    require(set(suites) == EXPECTED_SUITES, f"suite mismatch: {sorted(set(suites) ^ EXPECTED_SUITES)}")
    return suites, case_count


def cases_with_prefix(suite: dict[str, Any], prefix: str) -> list[dict[str, Any]]:
    return [entry for entry in suite["cases"] if entry["id"].startswith(prefix)]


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


def expected_retry_decision(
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


def validate_exhaustive_tables(suites: dict[str, dict[str, Any]]) -> dict[str, int]:
    suite = suites["03-idempotency-retry"]
    historical = cases_with_prefix(suite, "historical.")
    effects = cases_with_prefix(suite, "effect_delivery.")
    retries = cases_with_prefix(suite, "retry.")
    require(len(historical) == 198, f"expected 198 historical rows, found {len(historical)}")
    require(len(effects) == 70, f"expected 70 effect/delivery/evidence rows, found {len(effects)}")
    require(len(retries) == 135, f"expected 135 retry decisions, found {len(retries)}")

    states = {
        "accepted", "queued", "dispatched", "completed", "failed", "cancel_requested",
        "cancelled_before_dispatch", "cancelled_by_backend", "timed_out_before_dispatch",
        "fenced", "outcome_unknown",
    }
    outcomes = {"pending", "completed", "failed_no_effect", "partial_effect", "not_dispatched", "unknown"}
    expected_dispatch = {False, True, None}
    seen: set[tuple[str, str, bool | None]] = set()
    historical_valid_count = 0
    for entry in historical:
        triple = (entry.get("state"), entry.get("outcome"), entry.get("was_dispatched"))
        require(triple[0] in states and triple[1] in outcomes and triple[2] in expected_dispatch, f"bad historical row: {entry['id']}")
        require(triple not in seen, f"duplicate historical row: {entry['id']}")
        seen.add(triple)
        valid = historical_valid(*triple)
        require(entry["expected"]["valid"] is valid, f"historical row mismatch: {entry['id']}")
        historical_valid_count += int(valid)
    require(len(seen) == 11 * 6 * 3, "historical table is not exhaustive")
    require(historical_valid_count == 20, "historical table must preserve 20 valid rows")

    effect_names = {"not_requested", "pending", "confirmed", "not_observed", "contradicted", "unknown", "unsupported"}
    delivery_names = {"not_delivered", "delivery_uncertain", "delivered_unverified", "delivered_verified", "unknown"}
    effect_seen: set[tuple[str, str, bool]] = set()
    for entry in effects:
        triple = (
            entry.get("effect_confirmation"),
            entry.get("delivery_disposition"),
            entry.get("observation_evidence_present"),
        )
        require(triple[0] in effect_names and triple[1] in delivery_names and isinstance(triple[2], bool), f"bad effect/delivery/evidence row: {entry['id']}")
        require(triple not in effect_seen, f"duplicate effect/delivery/evidence row: {entry['id']}")
        effect_seen.add(triple)
        effect, delivery, evidence = triple
        requires_evidence = effect in {"confirmed", "not_observed", "contradicted"}
        dispatched = True
        delivery_valid = (
            (delivery == "not_delivered" and dispatched is False)
            or delivery == "delivery_uncertain"
            or (delivery in {"delivered_unverified", "delivered_verified"} and dispatched is True)
            or delivery == "unknown"
        )
        valid = delivery_valid and (not requires_evidence or evidence) and (
            (effect == "confirmed") == (delivery == "delivered_verified")
        )
        expected = {
            "valid": valid,
            "dispatched": True,
            "observation_evidence_required": requires_evidence,
            "confirmed_iff_delivered_verified": True,
        }
        require(entry["expected"] == expected, f"effect compatibility mismatch: {entry['id']}")
    require(len(effect_seen) == 7 * 5 * 2, "effect/delivery/evidence table is not exhaustive")

    retry_seen: set[tuple[str, str, str, str]] = set()
    normative_ready_rows = 0
    for entry in retries:
        key = (
            entry.get("delivery_disposition"),
            entry.get("key_mode"),
            entry.get("transfer_stage"),
            entry.get("destination_state"),
        )
        require(
            key[0] in delivery_names
            and key[1] in {"same_key_same_payload", "same_key_different_payload", "new_key"}
            and key[2] in {"before_transfer", "during_transfer", "after_transfer"}
            and key[3] in {"import_incomplete", "active", "ready"},
            f"bad retry row: {entry['id']}",
        )
        require(key not in retry_seen, f"duplicate retry row: {entry['id']}")
        retry_seen.add(key)
        require(entry["expected"] == expected_retry_decision(*key), f"retry decision mismatch: {entry['id']}")
        normative_ready_rows += int(entry["expected"]["normative_ready_state"])
    require(len(retry_seen) == 5 * 3 * 3 * 3, "retry table is not exhaustive")
    require(normative_ready_rows == 15, "retry table must contain exactly 15 normative ready-state rows")
    return {
        "historical_rows": len(historical),
        "historical_valid_rows": historical_valid_count,
        "historical_invalid_rows": len(historical) - historical_valid_count,
        "effect_delivery_rows": len(effects),
        "effect_delivery_evidence_rows": len(effects),
        "retry_rows": len(retries),
        "retry_decisions": len(retries),
        "normative_ready_retry_rows": normative_ready_rows,
        "recovery_retry_rows": len(retries) - normative_ready_rows,
    }


def validate_final_contract(suites: dict[str, dict[str, Any]]) -> dict[str, int]:
    suite = suites["14-final-contract-semantics"]
    typed = cases_with_prefix(suite, "typed.")
    bounds = cases_with_prefix(suite, "bounds.")
    parsers = cases_with_prefix(suite, "parser.")
    harness = cases_with_prefix(suite, "harness.")
    recognized = {"typed.", "bounds.", "parser.", "harness."}
    semantics = [entry for entry in suite["cases"] if not entry["id"].startswith(tuple(recognized))]
    require(len(typed) == 25, f"expected 25 typed discovery/audit rows, found {len(typed)}")
    require(len(bounds) == 17, f"expected 17 public-bound rows, found {len(bounds)}")
    require(len(parsers) == 6, f"expected 6 duplicate-known-field rows, found {len(parsers)}")
    require(len(harness) == 5, f"expected 5 pairing-aware Harness rows, found {len(harness)}")
    require(len(semantics) == 18, f"expected 18 final semantic rows, found {len(semantics)}")
    typed_seen: set[tuple[str, str, int | None]] = set()
    for entry in typed:
        operation = entry.get("operation")
        kind = entry.get("kind")
        value = entry.get("limit", entry.get("count"))
        require(operation in {"discover_targets", "get_audit_summary"}, f"bad typed operation: {entry['id']}")
        require(kind in {"request_limit", "response_count", "duplicate_target_id", "invalid_authority_scope", "invalid_audit_record", "unknown_field"}, f"bad typed kind: {entry['id']}")
        require((operation, kind, value) not in typed_seen, f"duplicate typed row: {entry['id']}")
        typed_seen.add((operation, kind, value))
        expected_response = "targets" if operation == "discover_targets" else "audit_summary"
        if kind == "request_limit":
            require(value in {0, 1, 100, 1024, 1025}, f"bad typed request limit: {entry['id']}")
            require(entry["expected"] == {"valid": 1 <= value <= 1024, "response_operation": expected_response}, f"typed request limit mismatch: {entry['id']}")
        elif kind == "response_count":
            require(value in {0, 1, 100, 1024, 1025}, f"bad typed response count: {entry['id']}")
            require(entry["expected"] == {"valid": value <= 1024, "response_operation": expected_response}, f"typed response count mismatch: {entry['id']}")
        else:
            require(entry["expected"] == {"valid": False}, f"typed invalid-row mismatch: {entry['id']}")
    require(len(typed_seen) == 25, "typed operation table is not exhaustive")

    bound_seen: set[tuple[str, int]] = set()
    for entry in bounds:
        boundary = entry.get("boundary")
        value = entry.get("size", entry.get("count"))
        key = (boundary, value)
        require(key not in bound_seen, f"duplicate public-bound row: {entry['id']}")
        bound_seen.add(key)
        if boundary == "request_bytes":
            valid = value in {1048576}
        elif boundary in {"text", "evidence_interpretation"}:
            valid = value == 16384
        elif boundary == "proof":
            valid = value in {1, 65536}
        elif boundary == "collection":
            valid = value == 1024
        elif boundary in {"transfer_records", "observation_nodes"}:
            valid = value == 4096
        else:
            fail(f"unknown public boundary: {entry['id']}")
        expected = {"valid": valid, "boundary": boundary}
        expected["count" if boundary in {"collection", "transfer_records", "observation_nodes"} else "size"] = value
        require(entry["expected"] == expected, f"public-bound mismatch: {entry['id']}")
    require(len(bound_seen) == 17, "public-bound table is not exhaustive")

    parser_fields = {
        "envelope": "request_id", "payload": "op", "request": "limit",
        "actor": "actor_id", "action": "operation_id",
        "transfer_record": "operation_lineage_id",
    }
    require({entry["boundary"] for entry in parsers} == set(parser_fields), "duplicate parser boundaries mismatch")
    for entry in parsers:
        require(entry["field"] == parser_fields[entry["boundary"]], f"duplicate parser field mismatch: {entry['id']}")
        require(entry["duplicate_value_identical"] is True, f"duplicate parser must use same value: {entry['id']}")
        require(entry["expected"] == {"valid": False, "reason": "duplicate_known_field", "baseline_valid": True}, f"duplicate parser expectation mismatch: {entry['id']}")

    expected_harness = {
        "harness.pair_targetless_human": {"valid": True, "human_confirmation_required": True},
        "harness.fence_ai_denied": {"valid": False, "error": "invalid_scope"},
        "harness.fence_human_allowed": {"valid": True, "human_confirmation_required": True},
        "harness.outer_inner_target_mismatch": {"valid": False, "error": "invalid_scope"},
        "harness.outer_inner_authority_mismatch": {"valid": False, "error": "invalid_scope"},
    }
    require({entry["id"]: entry["expected"] for entry in harness} == expected_harness, "pairing-aware Harness rows mismatch")

    expected_semantics = {
        "secret_proof.redacted_debug": {"debug_redacted": True, "authenticated_exposure_matches": True, "secret_in_vector": False},
        "remote_principal.runtime_attestation_wins": {"actor_from_runtime_evidence": True, "caller_assertion_authoritative": False, "evidence_required": True},
        "transfer_lineage.different_target_ids": {"same_lineage": True, "different_target_ids": True, "single_owner": True},
        "destination_active.retained_key_status_only": {"retained_status_allowed": True, "new_mutation_allowed": False, "redispatch_allowed": False},
        "missing_alias.transfer_incomplete": {"error": "transfer_incomplete", "treated_as_new_operation": False, "dispatch_allowed": False},
        "lost_activation_ack.durable_receipt": {"phase": "active", "durable_receipt": True, "second_activation_commit": False, "source_dispatch": False, "destination_new_dispatch": False},
        "typed_direction_d.remote_lease": {"direction": "connected_computer", "mode": "mobile_embedded", "target_kind": "desktop_app", "device_id_required": False, "lease_subordinate": True, "remote_lease_id_required": True},
        "activation.authorization_idempotent": {"unchanged_authorization_idempotent": True, "changed_nonce_or_hash_rejected": True},
        "activation.status_resolves_lost_ack": {"operation": "ResolveActivationCommit", "status": "active", "second_activation_commit": False},
        "activation.readiness_cleanup_coverage": {"frozen_reconciled_manifest_required": True, "exact_cleanup_union_required": True, "missing_held_input_cleanup_rejected": True},
        "activation.abort_requires_proof_and_fresh_epoch": {"source_seal_proof_required": True, "fresh_source_epoch_session_claim_fence_required": True, "repeat_identical_abort_idempotent": True, "redispatch": False},
        "authenticated_transfer.validation": {"pairing_grant_orientation_checked": True, "canonical_record_manifest_hashes_checked": True, "exact_count_duplicates_conflicts_aliases_completeness_checked": True, "fail_closed": True},
        "target_scoped.peer_session": {"target_and_authority_bound": True, "stale_generation_rejected": True, "phone_owned_session_accepted": False, "wrong_target_claim_fence_rejected": True},
        "audit.four_way_remote_attribution": {"human_actor_and_confirmation_distinct": True, "authenticated_remote_principal_distinct": True, "phone_app_distinct": True, "paired_computer_distinct": True},
        "effect.anchor": {"state": "completed", "outcome": "completed", "was_dispatched": True},
        "retry.incomplete_import_precedence": {"stage": "after_transfer", "destination_state": "import_incomplete", "disposition": "transfer_incomplete", "payload_compared": False, "redispatch_allowed": False},
        "alias.original_hashes_and_destination_authorization": {"original_canonical_hash_immutable": True, "original_payload_hash_immutable": True, "durable_tuple_immutable": True, "destination_authorization_required": True},
        "activation.receipt_verification_no_revival": {"durable_receipt_hash_verified": True, "stale_destination_generation_rejected": True, "second_activation_commit": False, "source_dispatch": False, "destination_new_dispatch": False},
    }
    indexed = {entry["id"]: entry for entry in semantics}
    require(set(indexed) == set(expected_semantics), "final semantic row set mismatch")
    for case_id, expected in expected_semantics.items():
        require(indexed[case_id]["expected"] == expected, f"final semantic mismatch: {case_id}")
    return {
        "typed_operation_rows": len(typed), "final_semantic_rows": len(semantics),
        "public_bound_rows": len(bounds), "duplicate_known_field_rows": len(parsers),
        "pairing_aware_harness_rows": len(harness),
    }


def target_result_valid(result: dict[str, Any]) -> bool:
    required = {
        "schema_version", "authority_scope", "session_id", "claim_id", "claim_epoch",
        "fence_epoch", "actor_id", "operation_id", "state", "outcome", "was_dispatched",
        "effect_confirmation", "delivery_disposition", "lease_invalidated", "error",
        "evidence", "accepted_at", "dispatched_at", "finished_at", "reconciled_at",
    }
    if set(result) != required:
        return False
    if result["schema_version"] != {"major": 1, "minor": 0}:
        return False
    if any(not isinstance(result[field], str) or not result[field] for field in (
        "session_id", "claim_id", "actor_id", "operation_id",
    )):
        return False
    scope = result["authority_scope"]
    if not isinstance(scope, dict) or scope.get("target_id") != "target:desktop-local-alpha" or scope.get("device_id") is not None:
        return False
    state = result["state"]
    outcome = result["outcome"]
    dispatched = result["was_dispatched"]
    effect = result["effect_confirmation"]
    delivery = result["delivery_disposition"]
    evidence = result["evidence"]
    accepted = result["accepted_at"]
    dispatched_at = result["dispatched_at"]
    finished = result["finished_at"]
    reconciled = result["reconciled_at"]
    terminal = state in {
        "completed", "failed", "cancelled_before_dispatch", "cancelled_by_backend",
        "timed_out_before_dispatch", "fenced", "outcome_unknown",
    }
    if terminal != (finished is not None) or ((state == "outcome_unknown") != (reconciled is not None)):
        return False
    if reconciled is not None and (reconciled < accepted or (finished is not None and reconciled < finished)):
        return False
    if finished is not None and finished < accepted:
        return False
    if dispatched_at is not None and dispatched_at < accepted:
        return False
    if dispatched_at is not None and finished is not None and finished < dispatched_at:
        return False
    if dispatched is True and dispatched_at is None:
        return False
    if dispatched_at is not None and dispatched is not True:
        return False
    if state == "dispatched" and (dispatched is not True or dispatched_at is None):
        return False
    delivery_valid = (
        (delivery == "not_delivered" and dispatched is False)
        or delivery in {"delivery_uncertain", "unknown"}
        or (delivery in {"delivered_unverified", "delivered_verified"} and dispatched is True)
    )
    requires_evidence = effect in {"confirmed", "not_observed", "contradicted"}
    effect_valid = (
        (not requires_evidence or evidence is not None)
        and (effect != "confirmed" or delivery == "delivered_verified")
        and (delivery != "delivered_verified" or effect == "confirmed")
    )
    return historical_valid(state, outcome, dispatched) and delivery_valid and effect_valid


def validate_target_results_and_remediation(suites: dict[str, dict[str, Any]]) -> dict[str, int]:
    suite = suites["15-target-result-and-remediation"]
    target_results = cases_with_prefix(suite, "target_result.")
    activation = cases_with_prefix(suite, "activation_status_table.")
    remediation = cases_with_prefix(suite, "second_remediation.")
    recognized = ("target_result.", "activation_status_table.", "second_remediation.")
    require(all(entry["id"].startswith(recognized) for entry in suite["cases"]), "unrecognized target/remediation row")
    require(len(target_results) == 18, f"expected 18 target-result rows, found {len(target_results)}")
    require(len(activation) == 72, f"expected 72 activation-status rows, found {len(activation)}")
    require(len(remediation) == 21, f"expected 21 second-remediation rows, found {len(remediation)}")
    expected_names = {
        "valid_without_phone_device_id", "valid_independent_lease_invalidation",
        "valid_accepted_without_fabricated_times", "unevidenced_confirmed",
        "unevidenced_not_observed", "unevidenced_contradicted", "evidenced_confirmed",
        "contradictory_confirmed_delivery", "contradictory_verified_effect",
        "true_dispatch_requires_time", "dispatch_before_acceptance", "finish_before_dispatch",
        "terminal_requires_finish", "nonterminal_rejects_finish", "unknown_requires_reconciliation",
        "valid_unknown_preserves_actual_reconciliation_time", "reconciliation_before_finish",
        "adapter_dispatch_with_uncertain_backend_delivery",
    }
    require({entry["id"].removeprefix("target_result.") for entry in target_results} == expected_names,
            "target-result case names do not match the frozen WP1 suite")
    valid_count = 0
    for entry in target_results:
        result = entry.get("result")
        require(isinstance(result, dict), f"target-result object missing: {entry['id']}")
        valid = target_result_valid(result)
        require(entry["expected"] == {"valid": valid}, f"target-result expectation mismatch: {entry['id']}")
        valid_count += int(valid)
    require(valid_count == 6, "target-result suite must preserve six valid and twelve invalid cases")

    statuses = ("not_authorized", "outcome_unknown", "committed", "aborted")
    actions = (
        "resume_source_seal", "reconcile_and_export", "resume_complete_export",
        "resume_staging_same_manifest", "retry_authorized_activation",
        "resolve_activation_commit", "revalidate_destination_before_ready",
        "destination_authority", "resume_source_only_with_proof_no_activation",
    )
    expected_activation: dict[str, tuple[str, str, bool, dict[str, Any]]] = {}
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
                case_id = f"activation_status_table.{status}.{action}.receipt_{str(receipt_present).lower()}"
                expected_activation[case_id] = (
                    status, action, receipt_present,
                    {"valid": valid, "status": status, "recovery_action": action, "receipt_required": receipt_required},
                )
    actual_activation = {
        entry["id"]: (
            entry.get("status"), entry.get("recovery_action"), entry.get("receipt_present"), entry["expected"]
        )
        for entry in activation
    }
    require(actual_activation == expected_activation, "closed activation status/recovery/receipt table mismatch")

    expected_remediation = {
        "activation_authorization_issued_at_required": {"valid": True, "issued_at_recorded": True, "missing_issued_at_rejected": True},
        "activation_authorization_must_predate_source_seal": {"valid": False, "error": "invalid_request"},
        "activation_authorization_must_not_expire_before_manifest": {"valid": False, "error": "invalid_request"},
        "activation_authorization_must_postdate_source_epoch": {"valid": False, "error": "invalid_request"},
        "activation_authorization_unchanged_idempotent": {"valid": True, "changed_authorization_rejected": True},
        "activation_receipt_core_rejects_predating_authorization": {"valid": False, "error": "invalid_request"},
        "activation_receipt_peer_rejects_stale_destination_generation": {"valid": False, "error": "stale_session"},
        "activation_receipt_wire_rejects_predating_authorization": {"valid": False, "error": "invalid_request"},
        "activation_lost_ack_retry_exact_no_second_commit": {"valid": True, "second_activation_commit": False, "source_dispatch": False, "destination_new_dispatch": False},
        "activation_lost_ack_changed_retry_conflict": {"valid": False, "error": "idempotency_conflict", "second_activation_commit": False},
        "activation_status_derived_from_durable_receipt": {"valid": True, "status": "committed", "second_activation_commit": False},
        "lease_renewal_rejects_observation_before_issuance": {"valid": False, "error": "invalid_request"},
        "lease_renewal_accepts_observation_at_issuance": {"valid": True, "new_expiry": 110},
        "lease_renewal_extends_prior_expiry": {"valid": True, "new_expiry": 130},
        "lease_renewal_rejects_observation_at_or_after_expiry": {"valid": False, "error": "invalid_request"},
        "target_fence_normal_does_not_require_emergency_policy_or_capability": {"valid": True, "emergency": False},
        "target_fence_emergency_rejects_normal_policy": {"valid": False, "error": "permission_denied"},
        "target_fence_emergency_rejects_missing_capability": {"valid": False, "error": "unsupported_capability"},
        "target_fence_emergency_accepts_policy_and_capability": {"valid": True, "emergency": True},
        "target_fence_rejects_wrong_authority_scope": {"valid": False, "error": "permission_denied"},
        "target_fence_rejects_stale_target_session_generation": {"valid": False, "error": "stale_session"},
    }
    require({entry["id"]: entry["expected"] for entry in remediation} == {
        f"second_remediation.{name}": expected for name, expected in expected_remediation.items()
    }, "second-remediation contract rows mismatch")
    return {
        "target_result_semantic_rows": len(target_results),
        "target_result_valid_rows": valid_count,
        "activation_status_table_rows": len(activation),
        "second_remediation_rows": len(remediation),
    }


def validate_transfers(suites: dict[str, dict[str, Any]]) -> dict[str, int]:
    crash_count = 0
    import_count = 0
    required_boundaries = {
        "before_request", "after_request", "after_source_sealed", "after_reconciled",
        "after_exported", "after_staged", "after_commit_authorized", "before_activation",
        "after_activation_before_ack", "after_ack_before_ready", "after_ready_before_completed",
    }
    required_faults = {"truncated", "corrupt", "unauthenticated", "missing_record", "duplicate_record"}
    required_remediated = {
        "destination_alias_retained": {"return": "retained_terminal", "original_payload_hash_matched": True, "redispatch": False},
        "destination_alias_unknown": {"return": "observe_and_reconcile", "error": None, "original_payload_hash_matched": True, "redispatch": False},
        "destination_alias_conflict": {"error": "idempotency_conflict", "import_complete": True, "redispatch": False},
        "activation_authorize_commit": {"authorization_required": True, "one_time_commit": True, "repeat_identical_commit_idempotent": True},
        "activation_ready": {"frozen_reconciled_manifest_required": True, "exact_required_input_cleanup_coverage": True},
        "activation_abort": {"source_seal_proof_required": True, "fresh_source_epoch_session_claim_fence_required": True, "redispatch": False},
        "authenticated_import": {"pairing_grant_orientation_integrity_count_duplicates_aliases_completeness_checked": True, "fail_closed": True, "dispatch_allowed": False},
    }
    for suite_name in ("07-transfer-host-to-phone", "08-transfer-phone-to-host"):
        suite = suites[suite_name]
        crashes = cases_with_prefix(suite, f"transfer.{suite_name[3:5]}.crash.")
        # The prefix above is intentionally not used for assertions; use explicit ids below.
        crashes = [entry for entry in suite["cases"] if ".crash." in entry["id"]]
        imports = [entry for entry in suite["cases"] if ".import." in entry["id"]]
        require(len(crashes) == 11, f"{suite_name}: expected 11 crash boundaries, found {len(crashes)}")
        require(len(imports) == 5, f"{suite_name}: expected 5 import faults, found {len(imports)}")
        require({entry["boundary"] for entry in crashes} == required_boundaries, f"{suite_name}: crash boundary mismatch")
        require({entry["import_fault"] for entry in imports} == required_faults, f"{suite_name}: import fault mismatch")
        indexed = {entry["id"]: entry for entry in suite["cases"]}
        direction = "host_to_phone" if suite_name.startswith("07-") else "phone_to_host"
        for name, expected in required_remediated.items():
            case_id = f"transfer.{direction}.{name}"
            require(case_id in indexed, f"{suite_name}: missing remediated row {name}")
            require(indexed[case_id]["expected"] == expected, f"{suite_name}: remediated row mismatch {name}")
        for entry in crashes:
            expected_dispatch = entry["boundary"] in {"before_request", "after_request"}
            require(entry["expected"]["dispatch_allowed"] is expected_dispatch, f"crash dispatch policy mismatch: {entry['id']}")
            require(entry["expected"]["redispatch"] is False, f"crash row permits redispatch: {entry['id']}")
        for entry in imports:
            expected_result = "transfer_rejected" if entry["import_fault"] == "unauthenticated" else "transfer_incomplete"
            require(entry["expected"]["result"] == expected_result, f"import disposition mismatch: {entry['id']}")
            require(entry["expected"]["fail_closed"] is True, f"import not fail-closed: {entry['id']}")
            require(entry["expected"]["dispatch_allowed"] is False, f"import permits dispatch: {entry['id']}")
        lineages = {entry.get("target_lineage_id") for entry in suite["cases"]}
        require(len(lineages) == 1 and None not in lineages, f"{suite_name}: stable lineage missing")
        for entry in suite["cases"]:
            require(isinstance(entry.get("source_target_id"), str) and entry["source_target_id"], f"{suite_name}: source target id missing")
            require(isinstance(entry.get("destination_target_id"), str) and entry["destination_target_id"], f"{suite_name}: destination target id missing")
            require(entry["source_target_id"] != entry["destination_target_id"], f"{suite_name}: source and destination target ids must differ")
        for entry in suite["cases"]:
            if any(token in entry["id"] for token in ("same_key", "lost_activation_ack", "incomplete_reconciliation", "missing_alias", "unknown_preservation", "source_restart", "destination_restart")):
                require(entry["expected"].get("redispatch", False) is False or entry["expected"].get("source_dispatch", False) is False or entry["expected"].get("dispatch_allowed", False) is False, f"transfer scenario permits redispatch: {entry['id']}")
        crash_count += len(crashes)
        import_count += len(imports)
    require(crash_count == 22, f"expected 22 transfer crash boundaries, found {crash_count}")
    require(import_count == 10, f"expected 10 transfer import faults, found {import_count}")
    return {"transfer_crash_boundaries": crash_count, "transfer_import_faults": import_count}


def validate_scenario_sentinels(suites: dict[str, dict[str, Any]]) -> int:
    required: dict[str, dict[str, dict[str, Any]]] = {
        "02-authority-lifecycle": {
            "emergency_fence_ledger_outage": {"fence_advanced": True, "journaled": True, "redispatch": False},
            "recovery_with_unreconciled_queue": {"error": "ownership_uncertain", "queue_preserved": True, "dispatch_allowed": False},
        },
        "03-idempotency-retry": {
            "restart_terminalizes_undispatched": {"state": "failed", "outcome": "failed_no_effect", "was_dispatched": False, "redispatch": False},
            "fence_terminalizes_queued": {"state": "fenced", "outcome": "not_dispatched", "was_dispatched": False, "redispatch": False},
        },
        "04-observation": {
            "effect_confirmation_survives_uncertain_delivery": {"effect_confirmation": "confirmed", "delivery_disposition": "delivery_uncertain", "evidence_retained": True},
        },
        "06-human-policy": {
            "credential_wrong_action_scope": {"error": "human_credential_wrong_scope", "accepted": False, "nonce_consumed": False},
        },
        "13-audit-privacy": {
            "restart_audited": {"backend_restart_recorded": True, "mutation_before_audit": False},
            "recovery_decision_audited": {"recovery_decision_recorded": True, "decision": "ready"},
            "local_actor_attribution": {"local_actor_recorded": True, "human_authority_inferred": False},
        },
    }
    for suite_name, direction in (
        ("07-transfer-host-to-phone", "host_to_phone"),
        ("08-transfer-phone-to-host", "phone_to_host"),
    ):
        required[suite_name] = {
            f"transfer.{direction}.dispatch_alias_before_effect": {"durable_alias_required": True, "effect_before_alias_allowed": False},
            f"transfer.{direction}.retained_result_integrity": {"result_hashed": True, "tampering_rejected": True},
            f"transfer.{direction}.retained_lookup_tampering": {"error": "integrity_failure", "fail_closed": True},
            f"transfer.{direction}.abort_recovery_requires_proof": {"proof_required": True, "reconciled_required": True, "redispatch": False},
            f"transfer.{direction}.stable_lineage_different_targets": {"same_lineage": True, "different_target_ids": True, "single_owner": True},
            f"transfer.{direction}.destination_active_retained_only": {"retained_key_status_allowed": True, "new_mutation_allowed": False, "redispatch_allowed": False},
            f"transfer.{direction}.lost_activation_ack": {"phase": "active", "durable_receipt": True, "second_activation_commit": False, "source_dispatch": False, "destination_new_dispatch": False},
            f"transfer.{direction}.resolve_lost_activation_ack": {"phase": "active", "durable_receipt": True, "second_activation_commit": False, "activation_acknowledged": True, "source_dispatch": False, "destination_new_dispatch": False},
            f"transfer.{direction}.missing_alias": {"error": "transfer_incomplete", "treated_as_new_operation": False, "dispatch_allowed": False},
            f"transfer.{direction}.source_after_transfer": {"return": "authority_transferred", "source_dispatch": False},
        }
    count = 0
    for suite_name, expectations in required.items():
        indexed = {entry["id"]: entry for entry in suites[suite_name]["cases"]}
        for case_id, expected in expectations.items():
            require(case_id in indexed, f"missing scenario sentinel: {suite_name}/{case_id}")
            for field, value in expected.items():
                require(indexed[case_id]["expected"].get(field) == value, f"scenario sentinel mismatch: {suite_name}/{case_id}/{field}")
            count += 1
    return count


def validate_parity(suites: dict[str, dict[str, Any]]) -> dict[str, int]:
    suite = suites["09-harness-parity"]
    cases = suite["cases"]
    require(len(cases) == 160, f"expected 160 adapter invocations, found {len(cases)}")
    groups: dict[str, list[dict[str, Any]]] = defaultdict(list)
    for entry in cases:
        require(entry.get("interface") in INTERFACES, f"bad interface: {entry['id']}")
        require(entry.get("payload_kind") in {"operation", "error", "result", "audit"}, f"bad payload kind: {entry['id']}")
        require(entry.get("mode") in {"desktop_installation", "mobile_embedded"}, f"bad mode: {entry['id']}")
        require(entry.get("direction") in DIRECTIONS, f"bad direction: {entry['id']}")
        require(entry["expected"].get("mock") is True, f"adapter mock marker missing: {entry['id']}")
        require(entry["expected"].get("real_transport_calls") == 0, f"real transport call declared: {entry['id']}")
        require(entry["expected"].get("native_api_calls") == 0, f"native API call declared: {entry['id']}")
        require(entry["expected"].get("semantic_payload_equal") is True, f"payload parity missing: {entry['id']}")
        require(entry["expected"].get("semantic_digest_equal") is True, f"digest parity missing: {entry['id']}")
        groups[entry["parity_group"]].append(entry)
    require(len(groups) == 32, f"expected 32 parity groups, found {len(groups)}")
    for group, entries in groups.items():
        require({entry["interface"] for entry in entries} == INTERFACES, f"parity group lacks an interface: {group}")
        require(len(entries) == 5, f"parity group size mismatch: {group}")
        require(len({(entry["mode"], entry["direction"], entry["payload_kind"]) for entry in entries}) == 1, f"parity group crosses semantics: {group}")
    return {"adapter_invocations": len(cases), "parity_groups": len(groups)}


def validate_isolation(suites: dict[str, dict[str, Any]], fixtures: dict[str, dict[str, Any]]) -> int:
    cases = suites["10-isolation-sentinels"]["cases"]
    require(len(cases) >= 20, f"expected at least 20 isolation sentinels, found {len(cases)}")
    axes = Counter()
    for entry in cases:
        axis = entry.get("isolation_axis")
        require(axis in {"target", "device", "authority", "pairing", "surface", "ledger", "interface", "mode", "endpoint_owner"}, f"bad isolation axis: {entry['id']}")
        axes[axis] += 1
        require(entry.get("target_fixture_id") in fixtures, f"bad target fixture: {entry['id']}")
        require(entry["expected"].get("dispatch_allowed") is False, f"isolation allows dispatch: {entry['id']}")
        require(entry["expected"].get("ledger_read_allowed") is False, f"isolation allows ledger read: {entry['id']}")
    require({"target", "device", "authority", "pairing", "surface", "ledger", "interface", "mode"}.issubset(axes), f"isolation axes incomplete: {sorted(axes)}")
    return len(cases)


def validate_snapshot_records() -> dict[str, int]:
    contract = ROOT / "reports" / "wp1-used-contract-snapshot.sha256"
    architecture = ROOT / "reports" / "architecture-used-snapshot.sha256"
    require(contract.is_file(), "missing final WP1 contract snapshot")
    require(architecture.is_file(), "missing architecture snapshot")
    require(sha256(contract) == FINAL_WP1_MANIFEST_SHA256, "active WP1 snapshot is not the exact frozen 174-file manifest")
    rows = [line.split("  ", 1) for line in contract.read_text(encoding="utf-8").splitlines() if line.strip()]
    require(len(rows) == FINAL_WP1_MANIFEST_FILES, "active WP1 snapshot file count mismatch")
    require(all(len(row) == 2 and re.fullmatch(r"[0-9a-f]{64}", row[0]) for row in rows), "active WP1 snapshot row format mismatch")
    architecture_rows = [line.split("  ", 1) for line in architecture.read_text(encoding="utf-8").splitlines() if line.strip()]
    require(architecture_rows == [
        [ARCHITECTURE_SHA256, "docs/architecture/phase1-system-architecture.md"],
        [WORK_PACKAGES_SHA256, "docs/architecture/phase1-work-packages-and-dag.md"],
    ], "architecture snapshot does not match the final WP1 architecture inputs")
    return {"contract_snapshot_files": len(rows), "architecture_snapshot_files": len(architecture_rows)}


def validate_manifest() -> tuple[int, int]:
    manifest_path = VECTORS / "manifest.json"
    manifest = load_json(manifest_path)
    require(manifest.get("schema") == MANIFEST_SCHEMA, "bad manifest schema")
    require(manifest.get("mock") is True, "manifest lacks mock marker")
    require(manifest.get("contract_manifest_sha256") == FINAL_WP1_MANIFEST_SHA256, "manifest lacks final WP1 contract hash")
    require(manifest.get("contract_manifest_files") == FINAL_WP1_MANIFEST_FILES, "manifest lacks final WP1 file count")
    files = manifest.get("files")
    fixtures = manifest.get("fixtures")
    require(isinstance(files, dict) and isinstance(fixtures, dict), "manifest files/fixtures must be objects")
    actual_vectors = {f"vectors/{path.name}" for path in VECTORS.glob("*.json") if path.name != "manifest.json"}
    actual_fixtures = {f"fixtures/{path.name}" for path in FIXTURES.glob("*.json")}
    require(set(files) == actual_vectors, f"manifest vector list mismatch: {sorted(set(files) ^ actual_vectors)}")
    require(set(fixtures) == actual_fixtures, f"manifest fixture list mismatch: {sorted(set(fixtures) ^ actual_fixtures)}")
    for name, digest in {**files, **fixtures}.items():
        require(isinstance(digest, str) and re.fullmatch(r"[0-9a-f]{64}", digest), f"bad digest for {name}")
        require(sha256(ROOT / name) == digest, f"SHA-256 mismatch for {name}")
    counts = manifest.get("counts")
    require(counts.get("vector_files") == len(files), "manifest vector count mismatch")
    require(counts.get("fixture_files") == len(fixtures), "manifest fixture count mismatch")
    require(counts.get("cases") == EXPECTED_CASES, f"manifest case count mismatch: expected {EXPECTED_CASES}")
    require(counts.get("historical_taxonomy_rows") == 198, "manifest historical row count mismatch")
    require(counts.get("effect_delivery_evidence_rows") == 70, "manifest effect row count mismatch")
    require(counts.get("retry_rows") == 135, "manifest retry row count mismatch")
    require(counts.get("normative_ready_retry_rows") == 15, "manifest normative retry count mismatch")
    require(counts.get("recovery_retry_rows") == 120, "manifest recovery retry count mismatch")
    require(counts.get("typed_operation_rows") == 25, "manifest typed operation row count mismatch")
    require(counts.get("target_result_semantic_rows") == 18, "manifest target-result row count mismatch")
    require(counts.get("activation_status_table_rows") == 72, "manifest activation status row count mismatch")
    require(counts.get("second_remediation_rows") == 21, "manifest second-remediation row count mismatch")
    return len(files), len(fixtures)


def validate_text_hygiene() -> dict[str, int]:
    """Catch whitespace damage and conflict markers in the untracked crate.

    `git diff --check` does not cover these new files because the whole crate is
    untracked during WP2. This scan is deterministic and standard-library only.
    """
    suffixes = {".rs", ".py", ".toml", ".md", ".json", ".sha256"}
    files = sorted(
        path for path in ROOT.rglob("*")
        if path.is_file() and path.suffix in suffixes
    )
    require(files, "no text files found for hygiene scan")
    violations: list[str] = []
    scanned_lines = 0
    for path in files:
        raw = path.read_bytes()
        if b"\x00" in raw:
            violations.append(f"{path.relative_to(ROOT)}: NUL byte")
        try:
            text = raw.decode("utf-8")
        except UnicodeDecodeError as exc:
            violations.append(f"{path.relative_to(ROOT)}: invalid UTF-8: {exc}")
            continue
        if text and not text.endswith("\n"):
            violations.append(f"{path.relative_to(ROOT)}: missing final newline")
        for line_number, line in enumerate(text.splitlines(), start=1):
            scanned_lines += 1
            if line.endswith((" ", "\t")):
                violations.append(f"{path.relative_to(ROOT)}:{line_number}: trailing whitespace")
            if line.startswith(("<<<<<<<", "=======", ">>>>>>>")):
                violations.append(f"{path.relative_to(ROOT)}:{line_number}: conflict marker")
    require(not violations, "text hygiene scan failed:\n" + "\n".join(violations))
    return {"text_files_scanned": len(files), "text_lines_scanned": scanned_lines}


def validate_mock_only_sources() -> dict[str, int]:
    forbidden = {
        "std::net": "real socket API",
        "TcpStream": "real TCP transport",
        "UdpSocket": "real UDP transport",
        "reqwest": "HTTP client",
        "tokio": "async runtime/transport",
        "std::process": "process execution",
        "Command::new": "process execution",
        "extern \"C\"": "native FFI",
        "libc": "native FFI",
        "CoreGraphics": "native macOS API",
        "AppKit": "native macOS API",
        "Accessibility": "native accessibility API",
    }
    files = sorted(SRC.rglob("*.rs"))
    require(files, "no Rust sources found")
    violations: list[str] = []
    scanned_lines = 0
    for path in files:
        text = strip_rust_comments(path.read_text(encoding="utf-8"))
        scanned_lines += len(text.splitlines())
        for token, description in forbidden.items():
            if token in text:
                violations.append(f"{path.relative_to(ROOT)}: {token} ({description})")
        if re.search(r"\bunsafe\s*\{", text):
            violations.append(f"{path.relative_to(ROOT)}: unsafe block")
    require(not violations, "mock-only source scan failed:\n" + "\n".join(violations))
    return {"rust_files_scanned": len(files), "rust_lines_scanned": scanned_lines, "violations": 0}


def main() -> None:
    fixtures, fixture_count = validate_fixtures()
    suites, case_count = validate_vectors(fixtures)
    tables = validate_exhaustive_tables(suites)
    final_contract = validate_final_contract(suites)
    target_results = validate_target_results_and_remediation(suites)
    transfers = validate_transfers(suites)
    scenario_sentinels = validate_scenario_sentinels(suites)
    parity = validate_parity(suites)
    isolation_count = validate_isolation(suites, fixtures)
    snapshots = validate_snapshot_records()
    vector_count, manifest_fixture_count = validate_manifest()
    text_hygiene = validate_text_hygiene()
    source_scan = validate_mock_only_sources()
    require(fixture_count == manifest_fixture_count, "fixture count mismatch after manifest validation")
    require(case_count == EXPECTED_CASES, f"expected {EXPECTED_CASES} final-contract cases, found {case_count}")

    print(json.dumps({
        "ok": True,
        "mock_only": True,
        "schema": SCHEMA,
        "fixture_files": fixture_count,
        "fixtures": len(fixtures),
        "directions": len({item["direction"] for item in fixtures.values()}),
        "vector_files": vector_count,
        "cases": case_count,
        "isolation_sentinels": isolation_count,
        **tables,
        **final_contract,
        **target_results,
        **transfers,
        "scenario_sentinels": scenario_sentinels,
        **parity,
        **snapshots,
        **text_hygiene,
        **source_scan,
    }, indent=2, sort_keys=True))


if __name__ == "__main__":
    main()
