#!/usr/bin/env python3
"""Deterministic checks for budget validation and fail-closed watermark behavior."""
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


def main():
    missing = run_without_budget()
    assert missing.returncode == 2 and "set MGO_TASK_BUDGET_MIB" in missing.stderr
    with patch.dict(os.environ, {"MGO_TASK_BUDGET_MIB": "100"}), patch.object(
        MODULE.shutil, "disk_usage", return_value=SimpleNamespace(free=199 * 1024 * 1024)
    ), patch("builtins.print"):
        assert MODULE.main() == 1
    with patch.dict(os.environ, {"MGO_TASK_BUDGET_MIB": "100"}), patch.object(
        MODULE.shutil, "disk_usage", return_value=SimpleNamespace(free=200 * 1024 * 1024)
    ), patch("builtins.print"):
        assert MODULE.main() == 0
    print("disk preflight tests: missing budget and watermark boundary passed")


if __name__ == "__main__":
    main()
