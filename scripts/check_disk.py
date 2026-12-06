#!/usr/bin/env python3
"""Fail-closed free-space preflight; never removes files or changes retention.

Ported from the Phase 0 gate (commit 14e8aa515576ec56b869f790c0e5b23d538f0f1f)
and adapted to the Phase 1 integration tree.

The budget is a *measured* number: it must come from the environment variable
``MGO_TASK_BUDGET_MIB`` and describe the expected peak of build artifacts and
temporary output for the task that is about to run. The preflight reserves
``2 x budget`` so that a build cannot start with only enough room for the
artifacts it is about to produce.

This script never deletes, moves, truncates, or otherwise mutates anything. It
only reads the free-space figure for the current working directory and fails
closed.
"""
from __future__ import annotations

import os
import shutil
import sys
from pathlib import Path

MIB = 1024 * 1024
RESERVE_MULTIPLIER = 2


def required_bytes() -> int:
    raw = os.environ.get("MGO_TASK_BUDGET_MIB")
    if raw is None:
        raise ValueError(
            "set MGO_TASK_BUDGET_MIB from measured artifact/temp peak plus expected growth"
        )
    try:
        mib = int(raw)
    except ValueError as exc:
        raise ValueError("MGO_TASK_BUDGET_MIB must be an integer") from exc
    if mib <= 0:
        raise ValueError("MGO_TASK_BUDGET_MIB must be positive")
    return mib * MIB


def main() -> int:
    try:
        budget = required_bytes()
    except ValueError as exc:
        print(f"disk preflight: {exc}", file=sys.stderr)
        return 2
    required = budget * RESERVE_MULTIPLIER
    usage = shutil.disk_usage(Path.cwd())
    free_mib = usage.free / MIB
    required_mib = required / MIB
    budget_mib = budget / MIB
    print(
        f"disk preflight: {free_mib:.0f} MiB free; {required_mib:.0f} MiB required "
        f"({RESERVE_MULTIPLIER}x measured task budget of {budget_mib:.0f} MiB, "
        f"rounded-up watermarks) at {Path.cwd()}"
    )
    if usage.free < required:
        print(
            "disk preflight: insufficient free space; stop before build/test/download",
            file=sys.stderr,
        )
        return 1
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
