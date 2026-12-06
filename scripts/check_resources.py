#!/usr/bin/env python3
"""Fail-closed local resource preflight for mgo Phase 1 heavy build/test work.

Ported from the Phase 0 gate (commit 14e8aa515576ec56b869f790c0e5b23d538f0f1f)
and revised for the Phase 1 guard issued by the coordinator on 2026-12-06.

Hosted CI must set ``MGO_RESOURCE_MODE=ci``. CI still enforces the configured
two-worker caps, but it does not apply the macOS host-pressure thresholds; the
free-space watermark is enforced for every mode by ``scripts/check_disk.py``.

Stop conditions (local mode), all fail closed:

* another heavy cargo/build/test process is running (machine-wide heavy cap 1);
* system-wide memory free below 25%;
* swap grew by more than 256 MiB over at least five minutes;
* free swap below 512 MiB;
* data-volume free space below 12 GiB, or below 2x the remaining build-artifact
  budget;
* the Orca renderer is unresponsive (saturated above 80% of one core) while
  build fan-out remains.

The retired Phase 0 rule "stop when swap used is above 75% of total swap" is
**not** part of this guard: an absolute swap-percentage threshold is not a
stop condition. The swap percentage is still reported for information only.
One-minute load average is likewise reported as a warning, not a stop.
"""
from __future__ import annotations

import json
import os
import platform
import re
import shutil
import subprocess
import sys
import time
from pathlib import Path
from typing import Any

MIB = 1024 * 1024
GIB = 1024 * MIB
MAX_JOBS = 2
LOAD_PAUSE = 8.0
LOAD_PAIR_WINDOW_SECONDS = 15 * 60
SWAP_DELTA_MIB = 256.0
SWAP_DELTA_WINDOW_SECONDS = 5 * 60
SWAP_FREE_PAUSE_MIB = 512.0
DATA_PAUSE_BYTES = 12 * GIB
DATA_ARTIFACT_MULTIPLIER = 2
MEMORY_FREE_PAUSE_PERCENT = 25.0
ORCA_RENDERER_PAUSE_PERCENT = 80.0
HEAVY_PROCESS_CAP = 1
HISTORY_RETENTION_SECONDS = 2 * 60 * 60
MAX_HISTORY_SAMPLES = 720

HEAVY_PROCESS_NAMES = {
    "cargo",
    "rustc",
    "rustdoc",
    "just",
    "make",
    "gmake",
    "cmake",
    "ninja",
    "gradle",
    "java",
    "mvn",
    "swift",
    "swiftc",
    "swift-frontend",
    "clang",
    "clang++",
    "cc",
    "c++",
    "gcc",
    "g++",
    "ld",
    "pytest",
    "go",
    "dotnet",
    "msbuild",
}


class MetricError(RuntimeError):
    pass


def _run(command: list[str]) -> str:
    try:
        result = subprocess.run(
            command,
            check=False,
            capture_output=True,
            text=True,
            timeout=5,
        )
    except (OSError, subprocess.TimeoutExpired) as error:
        raise MetricError(f"cannot run {' '.join(command)}: {error}") from error
    if result.returncode != 0:
        raise MetricError(f"{' '.join(command)} exited {result.returncode}")
    return result.stdout


def _size_mib(value: str, unit: str) -> float:
    multiplier = {"K": 1 / 1024, "M": 1, "G": 1024}.get(unit.upper())
    if multiplier is None:
        raise MetricError(f"unsupported swap size unit: {unit}")
    return float(value) * multiplier


def _swap_usage() -> tuple[float | None, float | None]:
    if platform.system() != "Darwin":
        return None, None
    output = _run(["sysctl", "-n", "vm.swapusage"])
    used = re.search(r"used\s*=\s*([0-9.]+)([KMG])", output, re.IGNORECASE)
    total = re.search(r"total\s*=\s*([0-9.]+)([KMG])", output, re.IGNORECASE)
    if not used or not total:
        raise MetricError("could not parse vm.swapusage")
    return _size_mib(used.group(1), used.group(2)), _size_mib(
        total.group(1), total.group(2)
    )


def _memory_free_percent() -> float | None:
    override = os.environ.get("MGO_MEMORY_FREE_PERCENT")
    if override is not None:
        try:
            value = float(override)
        except ValueError as error:
            raise MetricError("MGO_MEMORY_FREE_PERCENT must be numeric") from error
        if not 0 <= value <= 100:
            raise MetricError("MGO_MEMORY_FREE_PERCENT must be between 0 and 100")
        return value
    if platform.system() != "Darwin":
        return None
    output = _run(["memory_pressure", "-Q"])
    match = re.search(r"System-wide memory free percentage:\s*([0-9.]+)%", output)
    if not match:
        raise MetricError("could not parse memory_pressure -Q")
    return float(match.group(1))


def _artifact_budget_mib() -> float:
    """Remaining build-artifact budget, in MiB, from the measured task budget."""
    raw = os.environ.get("MGO_TASK_BUDGET_MIB")
    if raw is None:
        raise MetricError(
            "set MGO_TASK_BUDGET_MIB from measured artifact/temp peak plus expected growth"
        )
    try:
        value = float(raw)
    except ValueError as error:
        raise MetricError("MGO_TASK_BUDGET_MIB must be numeric") from error
    if value <= 0:
        raise MetricError("MGO_TASK_BUDGET_MIB must be positive")
    return value


def _ancestor_pids() -> set[int]:
    ancestors: set[int] = set()
    pid = os.getpid()
    while pid > 1 and pid not in ancestors:
        ancestors.add(pid)
        try:
            output = _run(["ps", "-o", "ppid=", "-p", str(pid)])
        except MetricError:
            break
        try:
            pid = int(output.strip())
        except ValueError:
            break
    return ancestors


def _active_heavy_processes() -> list[str]:
    output = _run(["ps", "-axo", "pid=,comm="])
    excluded = _ancestor_pids()
    active: list[str] = []
    for line in output.splitlines():
        match = re.match(r"\s*(\d+)\s+(.+)$", line)
        if not match:
            continue
        pid = int(match.group(1))
        command = match.group(2).strip()
        name = Path(command).name
        if pid not in excluded and name in HEAVY_PROCESS_NAMES:
            active.append(f"{pid}:{name}")
    return sorted(active)


def _orca_renderer_percent(active_heavy: list[str]) -> float | None:
    override = os.environ.get("MGO_ORCA_RENDERER_PERCENT")
    if override is not None:
        try:
            value = float(override)
        except ValueError as error:
            raise MetricError("MGO_ORCA_RENDERER_PERCENT must be numeric") from error
        if value < 0:
            raise MetricError("MGO_ORCA_RENDERER_PERCENT must not be negative")
        return value
    output = _run(["ps", "-axo", "comm=,pcpu="])
    renderer_values: list[float] = []
    for line in output.splitlines():
        match = re.match(r"\s*(.+?)\s+([0-9.]+)\s*$", line)
        if not match:
            continue
        command = match.group(1)
        lowered = command.lower()
        if "renderer" in lowered and ("orca" in lowered or "electron" in lowered):
            renderer_values.append(float(match.group(2)))
    if not renderer_values:
        return None
    return max(renderer_values)


def _positive_int_env(name: str, default: int) -> tuple[int | None, str | None]:
    raw = os.environ.get(name)
    if raw is None:
        return default, None
    try:
        value = int(raw)
    except ValueError:
        return default, f"{name} must be an integer"
    if value <= 0:
        return default, f"{name} must be positive"
    return value, None


def _flag_jobs(raw: str | None, name: str) -> tuple[int | None, str | None]:
    if not raw:
        return None, None
    match = re.search(r"(?:^|\s)-j(\d+)(?=\s|$)", raw)
    if match:
        return int(match.group(1)), None
    if re.search(r"(?:^|\s)-j(?=\s|$)", raw):
        return None, f"{name} uses an unbounded -j"
    return None, None


def configured_caps() -> tuple[dict[str, int | None], list[str]]:
    cargo_jobs, cargo_error = _positive_int_env("CARGO_BUILD_JOBS", MAX_JOBS)
    test_threads, test_error = _positive_int_env("RUST_TEST_THREADS", MAX_JOBS)
    cmake_jobs, cmake_error = _positive_int_env("CMAKE_BUILD_PARALLEL_LEVEL", MAX_JOBS)
    make_jobs, make_error = _flag_jobs(os.environ.get("MAKEFLAGS"), "MAKEFLAGS")
    ninja_jobs, ninja_error = _flag_jobs(os.environ.get("NINJAFLAGS"), "NINJAFLAGS")
    caps = {
        "cargo_build_jobs": cargo_jobs,
        "rust_test_threads": test_threads,
        "cmake_parallel_level": cmake_jobs,
        "make_jobs": make_jobs,
        "ninja_jobs": ninja_jobs,
    }
    errors = [error for error in (cargo_error, test_error, cmake_error, make_error, ninja_error) if error]
    for name, value in caps.items():
        if value is not None and value > MAX_JOBS:
            errors.append(f"{name}={value} exceeds the {MAX_JOBS}-worker cap")
    return caps, errors


def collect_metrics() -> dict[str, Any]:
    load1, load5, load15 = os.getloadavg()
    free_bytes = shutil.disk_usage(Path.cwd()).free
    swap_used, swap_total = _swap_usage()
    swap_free = (
        swap_total - swap_used
        if isinstance(swap_used, (int, float)) and isinstance(swap_total, (int, float))
        else None
    )
    memory_free = _memory_free_percent()
    active_heavy = _active_heavy_processes()
    renderer_percent = _orca_renderer_percent(active_heavy)
    return {
        "timestamp": time.time(),
        "platform": platform.system(),
        "load1": load1,
        "load5": load5,
        "load15": load15,
        "swap_used_mib": swap_used,
        "swap_total_mib": swap_total,
        "swap_free_mib": swap_free,
        "data_free_mib": free_bytes / MIB,
        "memory_free_percent": memory_free,
        "orca_renderer_percent": renderer_percent,
        "active_heavy_processes": active_heavy,
        "active_heavy_count": len(active_heavy),
    }


def load_history(path: Path) -> list[dict[str, Any]]:
    if not path.exists():
        return []
    try:
        value = json.loads(path.read_text())
    except (OSError, json.JSONDecodeError) as error:
        raise MetricError(f"could not read resource history {path}: {error}") from error
    if not isinstance(value, list):
        raise MetricError("resource history must be a JSON list")
    history = [sample for sample in value if isinstance(sample, dict)]
    now = time.time()
    return [
        sample
        for sample in history
        if isinstance(sample.get("timestamp"), (int, float))
        and now - sample["timestamp"] <= HISTORY_RETENTION_SECONDS
    ][-MAX_HISTORY_SAMPLES:]


def save_history(path: Path, history: list[dict[str, Any]], sample: dict[str, Any]) -> None:
    path.parent.mkdir(parents=True, exist_ok=True)
    trimmed = (history + [sample])[-MAX_HISTORY_SAMPLES:]
    temporary = path.with_suffix(path.suffix + ".tmp")
    temporary.write_text(json.dumps(trimmed, sort_keys=True) + "\n")
    temporary.replace(path)


def _recent_previous(history: list[dict[str, Any]], now: float) -> dict[str, Any] | None:
    if not history:
        return None
    previous = history[-1]
    age = now - float(previous.get("timestamp", 0))
    return previous if 0 <= age <= LOAD_PAIR_WINDOW_SECONDS else None


def _swap_baseline(history: list[dict[str, Any]], now: float) -> dict[str, Any] | None:
    candidates = []
    for sample in history:
        age = now - float(sample.get("timestamp", 0))
        if SWAP_DELTA_WINDOW_SECONDS <= age <= HISTORY_RETENTION_SECONDS:
            candidates.append((age, sample))
    if not candidates:
        return None
    return min(candidates, key=lambda item: item[0])[1]


def evaluate(
    sample: dict[str, Any],
    history: list[dict[str, Any]],
    mode: str,
    caps: dict[str, int | None],
    cap_errors: list[str],
    artifact_budget_mib: float | None = None,
) -> dict[str, Any]:
    errors = list(cap_errors)
    pauses: list[str] = []
    warnings: list[str] = []
    now = float(sample["timestamp"])
    previous = _recent_previous(history, now)
    load1 = sample.get("load1")
    consecutive_high_load = bool(
        mode == "local"
        and isinstance(load1, (int, float))
        and load1 > LOAD_PAUSE
        and previous is not None
        and isinstance(previous.get("load1"), (int, float))
        and previous["load1"] > LOAD_PAUSE
    )

    swap_used = sample.get("swap_used_mib")
    swap_total = sample.get("swap_total_mib")
    swap_percent = (
        swap_used / swap_total * 100
        if isinstance(swap_used, (int, float))
        and isinstance(swap_total, (int, float))
        and swap_total > 0
        else None
    )
    baseline = _swap_baseline(history, now)
    swap_delta = None
    if (
        baseline is not None
        and isinstance(swap_used, (int, float))
        and isinstance(baseline.get("swap_used_mib"), (int, float))
    ):
        swap_delta = swap_used - baseline["swap_used_mib"]

    if mode == "local":
        if sample.get("platform") != "Darwin":
            errors.append("local resource mode requires macOS; set MGO_RESOURCE_MODE=ci off-host")
        for key in (
            "load1",
            "data_free_mib",
            "swap_used_mib",
            "swap_total_mib",
            "swap_free_mib",
            "memory_free_percent",
        ):
            if sample.get(key) is None:
                errors.append(f"required local metric is unavailable: {key}")
        if sample.get("active_heavy_count", 0) >= HEAVY_PROCESS_CAP:
            active = ", ".join(sample.get("active_heavy_processes", []))
            pauses.append(
                "another heavy build/test is active "
                f"({active}); the machine-wide heavy cap is {HEAVY_PROCESS_CAP}"
            )
        if consecutive_high_load:
            # Load average is reported, not blocking: on this host the 1-minute
            # load was already above 22 before any build started, driven by
            # macOS background daemons, which blocked heavy work for hours
            # without indicating unsafe memory, disk, or swap pressure.
            warnings.append(
                f"1-minute load {load1:.2f} exceeded {LOAD_PAUSE:.0f} on two consecutive checks (reported, not blocking)"
            )
        memory_free = sample.get("memory_free_percent")
        if isinstance(memory_free, (int, float)) and memory_free < MEMORY_FREE_PAUSE_PERCENT:
            pauses.append(
                f"system-wide memory free {memory_free:.1f}% is below {MEMORY_FREE_PAUSE_PERCENT:.0f}%"
            )
        if swap_delta is not None and swap_delta > SWAP_DELTA_MIB:
            pauses.append(
                f"swap grew {swap_delta:.1f} MiB over at least 5 minutes "
                f"(guard threshold {SWAP_DELTA_MIB:.0f} MiB)"
            )
        swap_free = sample.get("swap_free_mib")
        if isinstance(swap_free, (int, float)) and swap_free < SWAP_FREE_PAUSE_MIB:
            pauses.append(
                f"free swap {swap_free:.1f} MiB is below {SWAP_FREE_PAUSE_MIB:.0f} MiB"
            )
        data_free_mib = sample.get("data_free_mib")
        if isinstance(data_free_mib, (int, float)) and data_free_mib * MIB < DATA_PAUSE_BYTES:
            pauses.append("Data-volume free space is below 12 GiB")
        if (
            isinstance(data_free_mib, (int, float))
            and artifact_budget_mib is not None
            and data_free_mib < DATA_ARTIFACT_MULTIPLIER * artifact_budget_mib
        ):
            pauses.append(
                "Data-volume free space is below "
                f"{DATA_ARTIFACT_MULTIPLIER}x the remaining build-artifact budget "
                f"({DATA_ARTIFACT_MULTIPLIER * artifact_budget_mib:.0f} MiB)"
            )
        renderer = sample.get("orca_renderer_percent")
        fanout_remains = sample.get("active_heavy_count", 0) > 0 or any(
            isinstance(value, int) and value > 1
            for value in caps.values()
        )
        if (
            isinstance(renderer, (int, float))
            and renderer > ORCA_RENDERER_PAUSE_PERCENT
            and fanout_remains
        ):
            pauses.append(
                f"Orca renderer {renderer:.1f}% exceeds {ORCA_RENDERER_PAUSE_PERCENT:.0f}% of one core "
                "while build fan-out remains"
            )

    return {
        "ok": not errors and not pauses,
        "mode": mode,
        "metrics": sample,
        "configured_caps": caps,
        "artifact_budget_mib": artifact_budget_mib,
        "load_consecutive_high": consecutive_high_load,
        "swap_used_percent": swap_percent,
        "swap_used_percent_is_informational_only": True,
        "swap_delta_5m_mib": swap_delta,
        "swap_free_mib": sample.get("swap_free_mib"),
        "pause_reasons": pauses,
        "warnings": warnings,
        "errors": errors,
    }


def main() -> int:
    mode = os.environ.get("MGO_RESOURCE_MODE", "local")
    if mode not in {"local", "ci"}:
        print("resource preflight: MGO_RESOURCE_MODE must be local or ci", file=sys.stderr)
        return 2
    caps, cap_errors = configured_caps()
    if cap_errors:
        report = {
            "ok": False,
            "mode": mode,
            "configured_caps": caps,
            "pause_reasons": [],
            "errors": cap_errors,
        }
        print(json.dumps(report, sort_keys=True))
        for error in cap_errors:
            print(f"resource preflight: {error}", file=sys.stderr)
        return 2
    try:
        artifact_budget_mib = _artifact_budget_mib()
        sample = collect_metrics()
        state_path = Path(os.environ.get("MGO_RESOURCE_STATE", "target/mgo-resource-state.json"))
        history = [] if mode == "ci" else load_history(state_path)
        report = evaluate(sample, history, mode, caps, [], artifact_budget_mib)
        if mode == "local":
            save_history(state_path, history, sample)
    except (MetricError, OSError, ValueError) as error:
        print(f"resource preflight: {error}", file=sys.stderr)
        return 2
    print(json.dumps(report, sort_keys=True))
    for warning in report.get("warnings", []):
        print(f"resource preflight: warning: {warning}", file=sys.stderr)
    if report["errors"]:
        for error in report["errors"]:
            print(f"resource preflight: {error}", file=sys.stderr)
        return 2
    if report["pause_reasons"]:
        for reason in report["pause_reasons"]:
            print(f"resource preflight: pause: {reason}", file=sys.stderr)
        return 1
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
