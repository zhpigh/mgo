#!/usr/bin/env python3
"""Deterministic tests for the revised Phase 1 machine resource preflight.

Ported from the Phase 0 gate (commit 14e8aa515576ec56b869f790c0e5b23d538f0f1f)
and rewritten for the revised Phase 1 guard:

* swap growth above 256 MiB over at least five minutes stops the work, and the
  retired absolute swap-percentage threshold is gone;
* free swap below 512 MiB stops the work;
* system-wide memory free below 25% stops the work;
* data-volume free space below 12 GiB, or below 2x the remaining build-artifact
  budget, stops the work;
* another heavy build/test stops the work (machine-wide heavy cap 1);
* an unresponsive Orca renderer stops the work;
* load average is reported as a warning, not a stop condition.

Pure Python: no cargo, no host mutation.
"""
import importlib.util
import os
import sys
import tempfile
import time
from pathlib import Path
from unittest.mock import patch

sys.dont_write_bytecode = True

ROOT = Path(__file__).resolve().parents[2]
SCRIPT = ROOT / "scripts/check_resources.py"
SPEC = importlib.util.spec_from_file_location("check_resources", SCRIPT)
MODULE = importlib.util.module_from_spec(SPEC)
SPEC.loader.exec_module(MODULE)


def sample(**changes):
    value = {
        "timestamp": 1_000_000.0,
        "platform": "Darwin",
        "load1": 1.0,
        "load5": 1.0,
        "load15": 1.0,
        "swap_used_mib": 1_000.0,
        "swap_total_mib": 3_000.0,
        "data_free_mib": 100 * 1024,
        "memory_free_percent": 50.0,
        "orca_renderer_percent": 1.0,
        "active_heavy_processes": [],
        "active_heavy_count": 0,
    }
    value.update(changes)
    if "swap_free_mib" not in changes:
        used = value["swap_used_mib"]
        total = value["swap_total_mib"]
        value["swap_free_mib"] = (
            total - used
            if isinstance(used, (int, float)) and isinstance(total, (int, float))
            else None
        )
    return value


def caps():
    return {
        "cargo_build_jobs": 2,
        "rust_test_threads": 2,
        "cmake_parallel_level": 2,
        "make_jobs": None,
        "ninja_jobs": None,
    }


def evaluate(value, history=None, mode="local", configured=None, errors=None, budget=4096.0):
    return MODULE.evaluate(
        value,
        history or [],
        mode,
        configured or caps(),
        errors or [],
        budget,
    )


def main():
    # Baseline: a healthy host passes.
    assert evaluate(sample())["ok"]

    # The configured caps are enforced, an unbounded -j is rejected.
    with patch.dict(os.environ, {"CARGO_BUILD_JOBS": "3"}, clear=True):
        configured, errors = MODULE.configured_caps()
        assert configured["cargo_build_jobs"] == 3
        assert any("exceeds the 2-worker cap" in error for error in errors)
        assert not evaluate(sample(), configured=configured, errors=errors)["ok"]
    with patch.dict(os.environ, {"RUST_TEST_THREADS": "1"}, clear=True):
        configured, errors = MODULE.configured_caps()
        assert configured["rust_test_threads"] == 1 and not errors
    with patch.dict(os.environ, {"MAKEFLAGS": "-j"}, clear=True):
        _, errors = MODULE.configured_caps()
        assert any("unbounded -j" in error for error in errors)

    # Load average is reported, not blocking.
    high = sample(load1=9.0)
    assert evaluate(high)["ok"], "one high load observation is not two consecutive checks"
    previous = sample(timestamp=high["timestamp"] - 60, load1=9.0)
    paired = evaluate(high, [previous])
    assert paired["ok"], "load average is a warning, not a stop condition"
    assert paired["load_consecutive_high"]
    assert any("two consecutive checks" in warning for warning in paired["warnings"])

    # The retired absolute swap-percentage rule is gone: 80% used swap with
    # enough free swap and no growth does not stop the work.
    high_percent = sample(swap_used_mib=2_400.0, swap_total_mib=3_000.0)
    report = evaluate(high_percent)
    assert report["ok"], report["pause_reasons"]
    assert report["swap_used_percent"] > 75.0
    assert report["swap_used_percent_is_informational_only"] is True

    # Swap growth above 256 MiB over at least five minutes stops the work.
    grown = sample(swap_used_mib=2_800.0, swap_total_mib=8_000.0)
    baseline = sample(timestamp=grown["timestamp"] - 300, swap_used_mib=2_000.0)
    growth = evaluate(grown, [baseline])
    assert growth["swap_delta_5m_mib"] == 800.0
    assert not growth["ok"]
    assert any("swap" in reason and "5 minutes" in reason for reason in growth["pause_reasons"])
    assert evaluate(grown)["ok"], "swap delta needs a five-minute baseline"

    # Exactly 256 MiB of growth is not a stop; more than 256 MiB is.
    edge = sample(swap_used_mib=2_256.0, swap_total_mib=4_000.0)
    edge_baseline = sample(timestamp=edge["timestamp"] - 300, swap_used_mib=2_000.0)
    assert evaluate(edge, [edge_baseline])["ok"]
    edge_over = sample(swap_used_mib=2_257.0, swap_total_mib=4_000.0)
    assert not evaluate(edge_over, [edge_baseline])["ok"]

    # Free swap below 512 MiB stops the work.
    low_free_swap = sample(swap_used_mib=2_900.0, swap_total_mib=3_000.0)
    free_swap_report = evaluate(low_free_swap)
    assert not free_swap_report["ok"]
    assert any("free swap" in reason for reason in free_swap_report["pause_reasons"])

    # System-wide memory free below 25% stops the work; 25% itself does not.
    assert not evaluate(sample(memory_free_percent=24.9))["ok"]
    assert evaluate(sample(memory_free_percent=25.0))["ok"]

    # Data-volume free space below 12 GiB stops the work; 12 GiB does not.
    assert not evaluate(sample(data_free_mib=12 * 1024 - 1))["ok"]
    assert evaluate(sample(data_free_mib=12 * 1024))["ok"]

    # Data-volume free space below 2x the remaining build-artifact budget stops
    # the work, even when it is above the 12 GiB floor.
    assert not evaluate(sample(data_free_mib=20 * 1024), budget=20_000.0)["ok"]
    assert evaluate(sample(data_free_mib=20 * 1024), budget=10_000.0)["ok"]

    # An unresponsive Orca renderer stops the work while fan-out remains.
    assert not evaluate(sample(orca_renderer_percent=81.0))["ok"]
    assert evaluate(sample(orca_renderer_percent=80.0))["ok"]

    # Another heavy build/test stops the work (machine-wide heavy cap 1).
    active = sample(
        active_heavy_processes=["42:cargo"],
        active_heavy_count=1,
    )
    assert not evaluate(active)["ok"]
    assert any(
        "another heavy build/test" in reason and "heavy cap" in reason
        for reason in evaluate(active)["pause_reasons"]
    )

    # A missing required local metric fails closed.
    missing_metric = evaluate(sample(memory_free_percent=None))
    assert not missing_metric["ok"]
    assert any("required local metric" in error for error in missing_metric["errors"])

    # CI mode skips the host-pressure thresholds but still enforces the caps.
    ci_sample = sample(
        platform="Linux",
        load1=99.0,
        swap_used_mib=None,
        swap_total_mib=None,
        data_free_mib=1.0,
        memory_free_percent=None,
        orca_renderer_percent=99.0,
        active_heavy_processes=["42:cargo"],
        active_heavy_count=1,
    )
    assert evaluate(ci_sample, mode="ci")["ok"]
    assert not evaluate(ci_sample, mode="ci", errors=["cargo_build_jobs=3 exceeds cap"])["ok"]

    with tempfile.TemporaryDirectory(prefix="mgo-resource-test-") as tmp:
        state = Path(tmp) / "nested" / "state.json"
        now = time.time()
        first = sample(timestamp=now - 60)
        second = sample(timestamp=now)
        MODULE.save_history(state, [first], second)
        loaded = MODULE.load_history(state)
        assert len(loaded) == 2 and loaded[-1]["timestamp"] == second["timestamp"]

    print(
        "resource preflight tests: caps, load warning, swap growth, free swap, memory, "
        "Data volume, artifact budget, renderer, heavy-slot and CI mode passed"
    )


if __name__ == "__main__":
    main()
