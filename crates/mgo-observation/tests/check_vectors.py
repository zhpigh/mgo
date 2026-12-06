#!/usr/bin/env python3
"""Standard-library-only structural checks for WP10 observation vectors.

This checker validates source-vector shape and their deterministic arithmetic.
The Rust integration test exercises the actual state machines. No build, device,
network, credential or external service is used.
"""

import json
import pathlib
import sys

VECTOR_DIR = pathlib.Path(__file__).resolve().parent / "vectors"
SCENARIOS = {
    "frame-backpressure.json": "newest_frame_preference_bounded_queue_and_drop_accounting",
    "frame-credit-generation.json": "credit_generation_invalidates_old_tokens_and_exhaustion_is_counted",
    "frame-discontinuity-teardown.json": "discontinuity_clears_old_frames_and_teardown_invalidates_tokens",
    "ui-stale-ref-identity.json": "stable_identity_survives_geometry_change_but_refs_remain_revision_scoped",
    "freshness-effect-confirmation.json": "freshness_gates_wait_and_effect_confirmation",
    "bounded-control-lanes.json": "observer_backpressure_does_not_consume_reserved_control_capacity",
    "sensitive-artifacts-temporal.json": "screenshot_and_ocr_are_separate_grants_with_temporal_consistency",
    "remote-observation-default-deny.json": "remote_observation_is_default_deny_and_sensitive_reads_need_two_grants",
}


def load(name):
    with (VECTOR_DIR / name).open(encoding="utf-8") as source:
        value = json.load(source)
    assert value["schema"] == "mgo.observation.test-vector.v1", name
    assert value["scenario"] == SCENARIOS[name], name
    return value


def main():
    with (VECTOR_DIR / "manifest.json").open(encoding="utf-8") as source:
        manifest = json.load(source)
    assert manifest["schema"] == "mgo.observation.vector-manifest.v1"
    assert manifest["evidence_level"] == "L0/L1 mock-only"
    assert manifest["item_97_done"] is False
    assert sorted(manifest["files"]) == sorted(SCENARIOS)
    for name in manifest["files"]:
        load(name)

    crate_root = pathlib.Path(__file__).resolve().parents[1]
    cargo_manifest = (crate_root / "Cargo.toml").read_text(encoding="utf-8")
    wait_source = (crate_root / "src" / "wait.rs").read_text(encoding="utf-8")
    assert 'mgo-core = { path = "../mgo-core" }' in cargo_manifest
    assert "pub use mgo_core::phase1::delivery::EffectConfirmation;" in wait_source
    assert "EffectConfirmation::Unsupported" in wait_source
    assert "device_capture" not in wait_source and "std::thread::sleep" not in wait_source

    value = load("frame-backpressure.json")
    frames = value["frames"]
    expected = value["expected"]
    assert frames[-1]["sequence"] == expected["preview_sequence"]
    assert value["request"]["max_queued_frames"] == expected["queued_frames"]
    assert expected["dropped_sequences"] == list(range(1, expected["queued_frames"] + 1))
    assert sum(frame["byte_len"] for frame in frames[-expected["queued_frames"] :]) == expected["queued_bytes"]

    value = load("frame-credit-generation.json")
    assert value["grant"]["credit_generation"] > value["request"].get("credit_generation", 1)
    assert value["expected"]["dropped_frames"] == 2

    value = load("frame-discontinuity-teardown.json")
    assert value["frames"][2]["discontinuity"] is True
    assert value["expected"]["stale_frames_cleared"] == 2
    assert value["close"]["reason"] == "session_fenced"

    value = load("ui-stale-ref-identity.json")
    first, second = value["snapshots"]
    assert first["stable_id"] == second["stable_id"]
    assert first["node_id"] != second["node_id"]
    assert first["bounds"] != second["bounds"]
    assert second["revision"] == first["revision"] + 1
    assert value["invalidation"]["replacement_revision"] > value["invalidation"]["invalidated_revision"]

    value = load("freshness-effect-confirmation.json")
    for observation in value["observations"]:
        assert observation["fresh_until"] > observation["observed_at"]
    for check in value["checks"]:
        if check["name"] == "fresh_satisfied":
            assert check["now"] < check["deadline"]
        elif check["name"] == "deadline_passed":
            assert check["now"] >= check["deadline"]
    assert value["expected_contradicted_generation"] > value["expected_confirmed_generation"]

    value = load("bounded-control-lanes.json")
    expected = value["expected"]
    assert len(expected["service_order"]) == len(set(expected["service_order"]))
    assert expected["service_order"][0] == "fence"
    assert expected["media_queued_while_observer_blocked"] <= value["frame_request"]["max_queued_frames"]
    assert value["control_config"]["maximum_heartbeat"] >= expected["heartbeat_after_second_heartbeat"]

    value = load("sensitive-artifacts-temporal.json")
    assert value["screenshot"]["allow_remote"] is False
    assert value["ocr"]["allow_remote"] is False
    assert value["screenshot"]["generation"] == value["ocr"]["generation"]
    assert value["mismatched_ocr"]["generation"] != value["screenshot"]["generation"]
    assert abs(value["screenshot"]["captured_at"] - value["ocr"]["captured_at"]) <= value["grant"]["maximum_age_ms"]

    value = load("remote-observation-default-deny.json")
    assert "frame" in value["grant"]["classes"]
    assert "screenshot" in value["grant"]["classes"]
    assert "ui_tree" not in value["grant"]["classes"]
    assert value["expected"]["default_policy_grant_construction"] == "remote_observation_denied"
    assert value["expected"]["screenshot_with_both_grants"] == "accepted"

    print("validated 8 observation source vectors (standard-library JSON/arithmetic checks)")
    return 0


if __name__ == "__main__":
    try:
        sys.exit(main())
    except (AssertionError, KeyError, TypeError, json.JSONDecodeError) as error:
        print(f"observation vector validation failed: {error}", file=sys.stderr)
        sys.exit(1)
