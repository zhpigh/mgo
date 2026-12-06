#!/usr/bin/env python3
"""Deterministic tests for the machine resource preflight policy."""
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
    return value


def caps():
    return {
        "cargo_build_jobs": 2,
        "rust_test_threads": 2,
        "cmake_parallel_level": 2,
        "make_jobs": None,
        "ninja_jobs": None,
    }


def evaluate(value, history=None, mode="local", configured=None, errors=None):
    return MODULE.evaluate(
        value,
        history or [],
        mode,
        configured or caps(),
        errors or [],
    )


def main():
    assert evaluate(sample())["ok"]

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

    high = sample(load1=9.0)
    assert evaluate(high)["ok"], "one high load observation is not two consecutive checks"
    previous = sample(timestamp=high["timestamp"] - 60, load1=9.0)
    paired = evaluate(high, [previous])
    assert not paired["ok"] and paired["load_consecutive_high"]
    assert any("two consecutive checks" in reason for reason in paired["pause_reasons"])

    swap_high = sample(swap_used_mib=2_400.0)
    swap_baseline = sample(timestamp=swap_high["timestamp"] - 300, swap_used_mib=2_000.0)
    swap_report = evaluate(swap_high, [swap_baseline])
    assert swap_report["swap_delta_5m_mib"] == 400.0
    assert not swap_report["ok"]
    assert any("swap" in reason and "5 minutes" in reason for reason in swap_report["pause_reasons"])
    assert evaluate(swap_high)["ok"], "swap delta needs a five-minute baseline"

    assert not evaluate(sample(data_free_mib=19 * 1024))["ok"]
    assert not evaluate(sample(memory_free_percent=9.0))["ok"]
    assert not evaluate(sample(orca_renderer_percent=81.0))["ok"]
    active = sample(
        active_heavy_processes=["42:cargo"],
        active_heavy_count=1,
    )
    assert not evaluate(active)["ok"]
    assert any("another heavy build/test" in reason for reason in evaluate(active)["pause_reasons"])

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

    print("resource preflight tests: caps, load, swap, memory, Data, renderer, heavy-slot and CI mode passed")


if __name__ == "__main__":
    main()
