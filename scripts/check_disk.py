#!/usr/bin/env python3
"""Fail-closed free-space preflight; never removes files or changes retention."""
import os
import shutil
import sys
from pathlib import Path


def required_bytes() -> int:
    raw = os.environ.get("MGO_TASK_BUDGET_MIB")
    if raw is None:
        raise ValueError("set MGO_TASK_BUDGET_MIB from measured artifact/temp peak plus expected growth")
    try:
        mib = int(raw)
    except ValueError as exc:
        raise ValueError("MGO_TASK_BUDGET_MIB must be an integer") from exc
    if mib <= 0:
        raise ValueError("MGO_TASK_BUDGET_MIB must be positive")
    return mib * 1024 * 1024


def main() -> int:
    try:
        required = required_bytes() * 2
    except ValueError as exc:
        print(f"disk preflight: {exc}", file=sys.stderr)
        return 2
    usage = shutil.disk_usage(Path.cwd())
    free_mib = usage.free / (1024 * 1024)
    required_mib = required / (1024 * 1024)
    print(f"disk preflight: {free_mib:.0f} MiB free; {required_mib:.0f} MiB required (2x measured task budget, rounded-up watermarks) at {Path.cwd()}")
    if usage.free < required:
        print("disk preflight: insufficient free space; stop before build/test/download", file=sys.stderr)
        return 1
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
