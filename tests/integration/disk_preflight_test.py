#!/usr/bin/env python3
"""Deterministic checks for budget validation and fail-closed watermark behavior.

Ported from the Phase 0 gate (commit 14e8aa515576ec56b869f790c0e5b23d538f0f1f).
The Phase 1 disk preflight keeps the Phase 0 behavior: the budget comes from
``MGO_TASK_BUDGET_MIB``, a missing or invalid budget fails closed, the
watermark is twice the measured budget, and the script never deletes
anything.

Pure Python: no cargo, no disk mutation.
"""
import sys

sys.dont_write_bytecode = True

import importlib.util
import os
import subprocess
from pathlib import Path
from types import SimpleNamespace
from unittest.mock import patch

ROOT = Path(__file__).resolve().parents[2]
SCRIPT = ROOT / "scripts/check_disk.py"
SPEC = importlib.util.spec_from_file_location("check_disk", SCRIPT)
MODULE = importlib.util.module_from_spec(SPEC)
SPEC.loader.exec_module(MODULE)


def run_without_budget():
    env = dict(os.environ)
    env.pop("MGO_TASK_BUDGET_MIB", None)
    return subprocess.run([sys.executable, str(SCRIPT)], env=env, capture_output=True, text=True)


def run_with_budget(value):
    env = dict(os.environ)
    env["MGO_TASK_BUDGET_MIB"] = value
    return subprocess.run([sys.executable, str(SCRIPT)], env=env, capture_output=True, text=True)


def main():
    missing = run_without_budget()
    assert missing.returncode == 2 and "set MGO_TASK_BUDGET_MIB" in missing.stderr

    invalid = run_with_budget("not-a-number")
    assert invalid.returncode == 2 and "must be an integer" in invalid.stderr

    negative = run_with_budget("-1")
    assert negative.returncode == 2 and "must be positive" in negative.stderr

    with patch.dict(os.environ, {"MGO_TASK_BUDGET_MIB": "100"}), patch.object(
        MODULE.shutil, "disk_usage", return_value=SimpleNamespace(free=199 * 1024 * 1024)
    ), patch("builtins.print"):
        assert MODULE.main() == 1
    with patch.dict(os.environ, {"MGO_TASK_BUDGET_MIB": "100"}), patch.object(
        MODULE.shutil, "disk_usage", return_value=SimpleNamespace(free=200 * 1024 * 1024)
    ), patch("builtins.print"):
        assert MODULE.main() == 0

    # The preflight must not mutate the filesystem.
    assert not hasattr(MODULE, "unlink")
    assert not hasattr(MODULE, "rmtree")
    print("disk preflight tests: missing budget, invalid budget and watermark boundary passed")


if __name__ == "__main__":
    main()
