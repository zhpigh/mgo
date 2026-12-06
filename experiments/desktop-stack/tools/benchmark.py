#!/usr/bin/env python3
"""Reproducible minimal-shell benchmark and evidence validator.

The script does not build anything. It measures prebuilt release binaries, keeps
all raw launch/idle samples, and fails closed on incomplete runs.
"""
from __future__ import annotations

import argparse
import hashlib
import json
import math
import os
import platform
import re
import shutil
import subprocess
import sys
import time
import traceback
from datetime import datetime, timezone
from pathlib import Path
from typing import Any

SCHEMA_VERSION = 1
RAW_SAMPLES = "samples.jsonl"
RESULT_FILE = "result.json"
LAUNCH_TIMEOUT_SECONDS = 30.0
# Startup launches end on their own so each measured launch starts with no
# previous instance alive. The app must not exit before it writes its
# UI-ready marker, so the auto-exit delay is comfortably above the observed
# marker latency of the slower shell.
STARTUP_AUTO_EXIT_MS = 3000
PS_COMMAND = ["ps", "-axo", "pid=,ppid=,time=,rss=,comm="]
PS_SAMPLE_TIMEOUT_SECONDS = 5
PS_SAMPLE_ATTEMPTS = 3
PS_SAMPLE_RETRY_SECONDS = 2.0


def utc_now() -> str:
    return datetime.now(timezone.utc).isoformat()


def write_json(path: Path, value: Any) -> None:
    path.parent.mkdir(parents=True, exist_ok=True)
    temporary = path.with_suffix(path.suffix + ".tmp")
    temporary.write_text(json.dumps(value, indent=2, sort_keys=True) + "\n")
    temporary.replace(path)


def parse_ps_time(value: str) -> float:
    """Parse macOS ps CPU time: M:SS.ss, MM:SS.ss, or HH:MM:SS.ss."""
    parts = value.strip().split(":")
    if len(parts) == 2:
        minutes, seconds = parts
        hours = 0.0
    elif len(parts) == 3:
        hours, minutes, seconds = parts
    else:
        raise ValueError(f"unsupported ps time: {value!r}")
    return float(hours) * 3600 + float(minutes) * 60 + float(seconds)


def parse_ps_table(output: str) -> dict[int, dict[str, Any]]:
    processes: dict[int, dict[str, Any]] = {}
    for line in output.splitlines():
        match = re.match(r"\s*(\d+)\s+(\d+)\s+(\S+)\s+(\d+)\s+(.+)$", line)
        if not match:
            continue
        pid, ppid, cpu_time, rss_kib, command = match.groups()
        processes[int(pid)] = {
            "pid": int(pid),
            "ppid": int(ppid),
            "cpu_time_seconds": parse_ps_time(cpu_time),
            "rss_kib": int(rss_kib),
            "command": command.strip(),
        }
    return processes


def process_tree(root_pid: int, processes: dict[int, dict[str, Any]]) -> list[dict[str, Any]]:
    descendants = {root_pid}
    changed = True
    while changed:
        changed = False
        for pid, process in processes.items():
            if pid not in descendants and process["ppid"] in descendants:
                descendants.add(pid)
                changed = True
    return [dict(processes[pid]) for pid in sorted(descendants) if pid in processes]


def sample_process_tree(root_pid: int) -> dict[str, Any]:
    # `ps` can stall for seconds on a busy shared host. Retry the collection a
    # few times before giving up: a single transient timeout must not abort a
    # 300 s idle measurement that is otherwise valid. A hard failure after all
    # attempts still propagates, and the run is then recorded as incomplete.
    last_error: Exception | None = None
    for attempt in range(1, PS_SAMPLE_ATTEMPTS + 1):
        try:
            output = subprocess.run(
                PS_COMMAND,
                check=False,
                capture_output=True,
                text=True,
                timeout=PS_SAMPLE_TIMEOUT_SECONDS,
            )
        except (OSError, subprocess.TimeoutExpired) as error:
            last_error = error
            print(
                f"process-tree sample attempt {attempt}/{PS_SAMPLE_ATTEMPTS} failed: {error}",
                file=sys.stderr,
            )
            time.sleep(PS_SAMPLE_RETRY_SECONDS)
            continue
        if output.returncode != 0:
            last_error = RuntimeError(f"ps exited {output.returncode}: {output.stderr.strip()}")
            print(
                f"process-tree sample attempt {attempt}/{PS_SAMPLE_ATTEMPTS} failed: {last_error}",
                file=sys.stderr,
            )
            time.sleep(PS_SAMPLE_RETRY_SECONDS)
            continue
        tree = process_tree(root_pid, parse_ps_table(output.stdout))
        if not tree:
            last_error = RuntimeError(f"process {root_pid} is not visible in ps output")
            print(
                f"process-tree sample attempt {attempt}/{PS_SAMPLE_ATTEMPTS} failed: {last_error}",
                file=sys.stderr,
            )
            time.sleep(PS_SAMPLE_RETRY_SECONDS)
            continue
        return {
            "timestamp_ns": time.monotonic_ns(),
            "process_count": len(tree),
            "rss_sum_kib": sum(process["rss_kib"] for process in tree),
            "cpu_time_seconds_sum": sum(process["cpu_time_seconds"] for process in tree),
            "pids": [process["pid"] for process in tree],
            "per_process": tree,
        }
    raise RuntimeError(f"process-tree sampling failed after {PS_SAMPLE_ATTEMPTS} attempts: {last_error}")


def sha256_file(path: Path) -> str:
    digest = hashlib.sha256()
    with path.open("rb") as handle:
        for chunk in iter(lambda: handle.read(1024 * 1024), b""):
            digest.update(chunk)
    return digest.hexdigest()


def directory_size_bytes(path: Path) -> int:
    return sum(item.stat().st_size for item in path.rglob("*") if item.is_file())


def artifact_record(path: Path, kind: str) -> dict[str, Any]:
    stat = path.stat()
    size = stat.st_size if path.is_file() else directory_size_bytes(path)
    files = [path] if path.is_file() else sorted(item for item in path.rglob("*") if item.is_file())
    return {
        "kind": kind,
        "path": str(path.resolve()),
        "size_bytes": size,
        "sha256": sha256_file(path) if path.is_file() else None,
        "file_count": len(files),
        "files": [
            {
                "path": str(item.resolve()),
                "size_bytes": item.stat().st_size,
                "sha256": sha256_file(item),
            }
            for item in files
        ],
    }


def assemble_app_bundle(binary: Path, destination: Path, executable_name: str) -> Path:
    bundle = destination / f"{executable_name}.app"
    contents = bundle / "Contents"
    macos = contents / "MacOS"
    macos.mkdir(parents=True, exist_ok=False)
    shutil.copy2(binary, macos / executable_name)
    (contents / "Info.plist").write_text(
        """<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
  <key>CFBundleExecutable</key><string>{executable}</string>
  <key>CFBundleIdentifier</key><string>app.mgo.desktop-spike.{executable}</string>
  <key>CFBundleName</key><string>mgo</string>
  <key>CFBundlePackageType</key><string>APPL</string>
  <key>CFBundleShortVersionString</key><string>0.1.0</string>
  <key>LSMinimumSystemVersion</key><string>11.0</string>
  <key>NSHighResolutionCapable</key><true/>
</dict>
</plist>
""".format(executable=executable_name)
    )
    return bundle


def capture_tool_versions() -> dict[str, Any]:
    commands = {
        "cargo": ["cargo", "--version"],
        "rustc": ["rustc", "--version"],
        "python3": ["python3", "--version"],
        "node": ["node", "--version"],
        "npm": ["npm", "--version"],
        "sw_vers": ["sw_vers"],
        "uname": ["uname", "-a"],
        "xcodebuild": ["xcodebuild", "-version"],
    }
    versions: dict[str, Any] = {}
    for name, command in commands.items():
        try:
            completed = subprocess.run(
                command,
                check=False,
                capture_output=True,
                text=True,
                timeout=10,
            )
            versions[name] = {
                "command": command,
                "exit_code": completed.returncode,
                "stdout": completed.stdout.strip(),
                "stderr": completed.stderr.strip(),
            }
        except (OSError, subprocess.TimeoutExpired) as error:
            versions[name] = {"command": command, "error": str(error)}
    try:
        versions["git_head"] = {
            "command": ["git", "rev-parse", "HEAD"],
            "stdout": subprocess.run(
                ["git", "rev-parse", "HEAD"],
                check=False,
                capture_output=True,
                text=True,
                timeout=5,
            ).stdout.strip(),
        }
    except (OSError, subprocess.TimeoutExpired) as error:
        versions["git_head"] = {"error": str(error)}
    return versions


def wait_for_ready(
    process: subprocess.Popen[bytes],
    ready_file: Path,
    timeout: float,
    started_ns: int,
) -> int:
    while time.monotonic_ns() - started_ns < int(timeout * 1_000_000_000):
        if ready_file.exists():
            return time.monotonic_ns() - started_ns
        return_code = process.poll()
        if return_code is not None:
            raise RuntimeError(f"process exited {return_code} before UI-ready marker")
        time.sleep(0.005)
    raise TimeoutError(f"UI-ready marker did not appear within {timeout:.1f}s")


def append_sample(path: Path, sample: dict[str, Any]) -> None:
    with path.open("a", encoding="utf-8") as handle:
        handle.write(json.dumps(sample, sort_keys=True) + "\n")
        handle.flush()
        os.fsync(handle.fileno())


def terminate_process(process: subprocess.Popen[bytes]) -> int | None:
    if process.poll() is not None:
        return process.returncode
    process.terminate()
    try:
        process.wait(timeout=5)
    except subprocess.TimeoutExpired:
        process.kill()
        process.wait(timeout=5)
    return process.returncode


def launch_directory(raw_dir: Path, candidate: str, index: int, label: str) -> Path:
    """Return a candidate-scoped directory for one launch.

    Launch indices restart at 0 for every candidate, so the candidate must be
    part of the path. Without it, the second candidate's `00-process_cold`
    collided with the first candidate's directory and the whole run failed
    (see benchmark-failed-launch-dir-collision/).
    """
    return raw_dir / "launches" / candidate / f"{index:02d}-{label}"


def launch_once(
    candidate: str,
    binary: Path,
    raw_dir: Path,
    index: int,
    label: str,
    idle_seconds: int,
    samples_path: Path,
) -> dict[str, Any]:
    launch_dir = launch_directory(raw_dir, candidate, index, label)
    launch_dir.mkdir(parents=True, exist_ok=False)
    ready_file = launch_dir / "ready.txt"
    stdout_path = launch_dir / "stdout.log"
    stderr_path = launch_dir / "stderr.log"
    auto_exit_ms = (idle_seconds + 10) * 1000 if idle_seconds else STARTUP_AUTO_EXIT_MS
    command = [
        str(binary.resolve()),
        "--ready-file",
        str(ready_file.resolve()),
        "--auto-exit-ms",
        str(auto_exit_ms),
    ]
    (launch_dir / "command.json").write_text(
        json.dumps({"argv": command, "cwd": str(Path.cwd())}, indent=2) + "\n"
    )

    with stdout_path.open("wb") as stdout, stderr_path.open("wb") as stderr:
        spawn_started_ns = time.monotonic_ns()
        process = subprocess.Popen(command, stdout=stdout, stderr=stderr, cwd=Path.cwd())
        try:
            startup_ms = wait_for_ready(
                process,
                ready_file,
                LAUNCH_TIMEOUT_SECONDS,
                spawn_started_ns,
            ) / 1_000_000
            ready_payload = ""
            for _ in range(100):
                ready_payload = ready_file.read_text().strip()
                if ready_payload:
                    break
                time.sleep(0.001)
            if not ready_payload:
                raise RuntimeError("UI-ready marker existed but stayed empty")
            if idle_seconds:
                idle_samples: list[dict[str, Any]] = []
                idle_started = time.monotonic()
                next_sample = idle_started
                while time.monotonic() - idle_started < idle_seconds:
                    sample = sample_process_tree(process.pid)
                    sample["candidate"] = candidate
                    sample["launch_index"] = index
                    idle_samples.append(sample)
                    append_sample(samples_path, {"kind": "idle", **sample})
                    next_sample += 1.0
                    delay = next_sample - time.monotonic()
                    if delay > 0:
                        time.sleep(delay)
                exit_code = process.wait(timeout=15)
            else:
                idle_samples = []
                exit_code = process.wait(timeout=15)
        except BaseException:
            terminate_process(process)
            raise

    sample = {
        "kind": "startup",
        "candidate": candidate,
        "launch_index": index,
        "label": label,
        "startup_ms": startup_ms,
        "ready_payload": ready_payload,
        "exit_code": exit_code,
        "command": command,
        "ready_file": str(ready_file.resolve()),
        "stdout_log": str(stdout_path.resolve()),
        "stderr_log": str(stderr_path.resolve()),
        "idle_samples": idle_samples,
    }
    append_sample(samples_path, sample)
    return sample


def percentile(values: list[float], fraction: float) -> float | None:
    if not values:
        return None
    ordered = sorted(values)
    position = (len(ordered) - 1) * fraction
    lower = math.floor(position)
    upper = math.ceil(position)
    if lower == upper:
        return ordered[lower]
    return ordered[lower] + (ordered[upper] - ordered[lower]) * (position - lower)


def summarize_idle(samples: list[dict[str, Any]]) -> dict[str, Any]:
    if not samples:
        raise ValueError("idle run produced no process-tree samples")
    rss_values = [sample["rss_sum_kib"] for sample in samples]
    elapsed = (samples[-1]["timestamp_ns"] - samples[0]["timestamp_ns"]) / 1_000_000_000
    cpu_delta = samples[-1]["cpu_time_seconds_sum"] - samples[0]["cpu_time_seconds_sum"]
    cpu_percent = (cpu_delta / elapsed * 100) if elapsed > 0 else None
    return {
        "sample_count": len(samples),
        "duration_seconds": elapsed,
        "rss_sum_kib": {
            "first": rss_values[0],
            "median": percentile(rss_values, 0.5),
            "max": max(rss_values),
            "last": rss_values[-1],
        },
        "cpu_percent_one_core": cpu_percent,
        "max_process_count": max(sample["process_count"] for sample in samples),
        "final_process_tree": samples[-1]["per_process"],
        "rss_note": "Summed process RSS; shared pages may be counted more than once.",
    }


def run_candidate(
    candidate: str,
    binary: Path,
    bundle_name: str,
    output_dir: Path,
    raw_dir: Path,
    iterations: int,
    idle_seconds: int,
    samples_path: Path,
) -> dict[str, Any]:
    binary = binary.resolve()
    if not binary.is_file():
        raise FileNotFoundError(f"missing {candidate} binary: {binary}")
    bundle = assemble_app_bundle(
        binary,
        output_dir / "artifacts",
        bundle_name,
    )
    # Launch the copy inside the assembled bundle so the process runs with a real
    # macOS bundle context (Info.plist, bundle identifier, high-resolution
    # capability). The bytes are identical to the release binary.
    bundle_executable = bundle / "Contents" / "MacOS" / bundle_name
    startup_samples: list[dict[str, Any]] = []
    idle_sample: dict[str, Any] | None = None
    for index in range(iterations):
        label = "process_cold" if index == 0 else "warm"
        sample = launch_once(
            candidate,
            bundle_executable,
            raw_dir,
            index,
            label,
            0,
            samples_path,
        )
        startup_samples.append(sample)
    idle_sample = launch_once(
        candidate,
        bundle_executable,
        raw_dir,
        iterations,
        "idle",
        idle_seconds,
        samples_path,
    )
    process_cold = [sample["startup_ms"] for sample in startup_samples if sample["label"] == "process_cold"]
    warm = [sample["startup_ms"] for sample in startup_samples if sample["label"] == "warm"]
    return {
        "artifact": {
            "binary": artifact_record(binary, "release-binary"),
            "minimal_app_bundle": artifact_record(bundle, "harness-assembled-app-bundle"),
            "bundle_note": "Minimal unsigned .app assembled by the harness; not a Tauri/Slint installer.",
            "launched_executable": str(bundle_executable.resolve()),
            "launch_note": (
                "The launched executable is a byte-identical copy of the release binary "
                "inside the assembled .app, so the process has a bundle context."
            ),
        },
        "startup": {
            "definition": "Process spawn to app-declared UI-ready marker; not compositor presentation.",
            "cache_control": "none; no reboot or cache purge",
            "cold_cache": {
                "status": "blocked",
                "reason": "True OS cold-cache startup requires a controlled reboot/cache reset not performed in this run.",
            },
            "process_cold_ms": process_cold,
            "warm_ms": warm,
            "all_ms": [sample["startup_ms"] for sample in startup_samples],
            "p50_ms": percentile(process_cold + warm, 0.50),
            "p95_ms": percentile(process_cold + warm, 0.95),
            "samples": startup_samples,
        },
        "idle": summarize_idle(idle_sample["idle_samples"]),
        "gpu": {
            "status": "blocked",
            "reason": "GPU utilization was not measured; macOS powermetrics requires privileges not used in this run.",
        },
        "scope": "minimal UI shell over deterministic mock state; no media or real device",
    }


def validate_result(result: dict[str, Any], base_dir: Path) -> list[str]:
    errors: list[str] = []
    if result.get("schema_version") != SCHEMA_VERSION:
        errors.append(f"schema_version must be {SCHEMA_VERSION}")
    if result.get("platform") not in {"macos", "windows", "linux"}:
        errors.append("platform must be macos, windows, or linux")
    candidates = result.get("candidates")
    if not isinstance(candidates, dict) or set(candidates) != {"tauri", "slint"}:
        errors.append("candidates must contain exactly tauri and slint")
        return errors
    for name, candidate in candidates.items():
        if not isinstance(candidate, dict):
            errors.append(f"{name}: candidate must be an object")
            continue
        artifact = candidate.get("artifact")
        if not isinstance(artifact, dict):
            errors.append(f"{name}: missing artifact")
        else:
            for key in ("binary", "minimal_app_bundle"):
                record = artifact.get(key)
                if not isinstance(record, dict):
                    errors.append(f"{name}: missing artifact.{key}")
                    continue
                size = record.get("size_bytes")
                if not isinstance(size, int) or isinstance(size, bool) or size <= 0:
                    errors.append(f"{name}: artifact.{key}.size_bytes must be positive")
                artifact_path = record.get("path")
                if not isinstance(artifact_path, str) or not artifact_path.strip():
                    errors.append(f"{name}: artifact.{key}.path must be a non-empty string")
                elif not Path(artifact_path).exists():
                    errors.append(f"{name}: artifact.{key}.path does not exist")
        startup = candidate.get("startup")
        if not isinstance(startup, dict):
            errors.append(f"{name}: missing startup")
            continue
        all_ms = startup.get("all_ms")
        if not isinstance(all_ms, list) or not all_ms:
            errors.append(f"{name}: startup.all_ms must be a non-empty list")
        else:
            for value in all_ms:
                if not isinstance(value, (int, float)) or isinstance(value, bool) or not math.isfinite(value) or value < 0:
                    errors.append(f"{name}: startup sample must be a finite non-negative number")
                    break
            # The published percentiles must be derived from the recorded samples,
            # not copied in from somewhere else.
            for key, fraction in (("p50_ms", 0.50), ("p95_ms", 0.95)):
                published = startup.get(key)
                expected = percentile(all_ms, fraction)
                if not isinstance(published, (int, float)) or isinstance(published, bool):
                    errors.append(f"{name}: startup.{key} must be numeric")
                elif expected is None or abs(published - expected) > 1e-6:
                    errors.append(
                        f"{name}: startup.{key} must equal the percentile of startup.all_ms"
                    )
        process_cold = startup.get("process_cold_ms")
        warm = startup.get("warm_ms")
        if isinstance(process_cold, list) and isinstance(warm, list) and isinstance(all_ms, list):
            if all_ms != process_cold + warm:
                errors.append(f"{name}: startup.all_ms must equal process_cold_ms + warm_ms")
        if startup.get("cold_cache", {}).get("status") != "blocked":
            errors.append(f"{name}: cold_cache must be blocked in this first run")
        for key in ("process_cold_ms", "warm_ms", "samples"):
            if key not in startup:
                errors.append(f"{name}: startup missing {key}")
        samples = startup.get("samples")
        if isinstance(samples, list):
            for sample in samples:
                if not isinstance(sample, dict):
                    errors.append(f"{name}: startup sample must be an object")
                    continue
                for key in ("ready_file", "stdout_log", "stderr_log"):
                    value = sample.get(key)
                    if not isinstance(value, str) or not value.strip():
                        errors.append(f"{name}: startup sample {key} must be a non-empty path")
                    elif not (base_dir / value).exists():
                        errors.append(f"{name}: startup sample {key} does not exist: {value!r}")
        idle = candidate.get("idle")
        if not isinstance(idle, dict):
            errors.append(f"{name}: missing idle")
        else:
            if not isinstance(idle.get("sample_count"), int) or idle["sample_count"] <= 0:
                errors.append(f"{name}: idle.sample_count must be positive")
            rss = idle.get("rss_sum_kib")
            if not isinstance(rss, dict) or not isinstance(rss.get("median"), (int, float)):
                errors.append(f"{name}: idle.rss_sum_kib.median must be numeric")
        if candidate.get("gpu", {}).get("status") != "blocked":
            errors.append(f"{name}: gpu must be blocked in this first run")
    raw_evidence = result.get("raw_evidence")
    if not isinstance(raw_evidence, list) or not raw_evidence:
        errors.append("raw_evidence must be a non-empty list")
    else:
        for value in raw_evidence:
            if not isinstance(value, str) or not value.strip():
                errors.append("raw evidence path must be a non-empty string")
            elif not (base_dir / value).exists():
                errors.append(f"raw evidence path does not exist: {value!r}")
    if result.get("platforms") != {"linux": "unverified", "windows": "unverified"}:
        errors.append("Windows and Linux must be marked unverified")
    return errors


def run_benchmark(args: argparse.Namespace) -> int:
    output_dir = args.output.resolve()
    output_dir.mkdir(parents=True, exist_ok=True)
    result_path = output_dir / RESULT_FILE
    if result_path.exists():
        print(f"refusing to overwrite existing result: {result_path}", file=sys.stderr)
        return 2
    raw_dir = output_dir / "raw"
    raw_dir.mkdir(parents=True, exist_ok=False)
    samples_path = raw_dir / RAW_SAMPLES
    samples_path.touch()
    started_at = utc_now()
    result: dict[str, Any] = {
        "schema_version": SCHEMA_VERSION,
        "platform": "macos" if platform.system() == "Darwin" else platform.system().lower(),
        "platform_version": platform.mac_ver()[0] if platform.system() == "Darwin" else platform.release(),
        "scope": "minimal UI shell only; no media, device, transport, native API, or account access",
        "started_at": started_at,
        "tool_versions": capture_tool_versions(),
        "build": {
            "profile": "release",
            "command": args.build_command,
            "cargo_jobs": 2,
            "profile_settings": {
                "opt-level": "s",
                "lto": "thin",
                "codegen-units": 1,
                "panic": "abort",
                "strip": True,
            },
        },
        "benchmark": {
            "iterations": args.iterations,
            "idle_seconds": args.idle_seconds,
            "launch_timeout_seconds": LAUNCH_TIMEOUT_SECONDS,
            "sample_interval_seconds": 1.0,
        },
        "candidates": {},
        "platforms": {"windows": "unverified", "linux": "unverified"},
        "raw_evidence": [f"raw/{RAW_SAMPLES}"],
    }
    try:
        for candidate, binary, bundle_name in (
            ("tauri", args.tauri, "mgo-desktop-tauri"),
            ("slint", args.slint, "mgo-desktop-slint"),
        ):
            print(f"benchmarking {candidate}: {binary}", flush=True)
            result["candidates"][candidate] = run_candidate(
                candidate,
                binary,
                bundle_name,
                output_dir,
                raw_dir,
                args.iterations,
                args.idle_seconds,
                samples_path,
            )
            write_json(output_dir / f"{candidate}-partial.json", result["candidates"][candidate])
        result["ended_at"] = utc_now()
        errors = validate_result(result, output_dir)
        if errors:
            raise RuntimeError("result schema validation failed: " + "; ".join(errors))
        write_json(result_path, result)
        print(f"wrote {result_path}")
        return 0
    except BaseException as error:
        result["ended_at"] = utc_now()
        result["status"] = "incomplete"
        result["error"] = str(error)
        result["traceback"] = traceback.format_exc()
        write_json(output_dir / "incomplete.json", result)
        print(f"benchmark incomplete: {error}", file=sys.stderr)
        return 1


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    subparsers = parser.add_subparsers(dest="command", required=True)

    run = subparsers.add_parser("run", help="measure prebuilt release binaries")
    run.add_argument("--tauri", type=Path, required=True)
    run.add_argument("--slint", type=Path, required=True)
    run.add_argument("--output", type=Path, required=True)
    run.add_argument("--iterations", type=int, default=10)
    run.add_argument("--idle-seconds", type=int, default=300)
    run.add_argument(
        "--build-command",
        default="cargo build --release -p mgo-desktop-tauri -p mgo-desktop-slint -j 2",
    )
    run.set_defaults(func=lambda args: run_benchmark(args))

    validate = subparsers.add_parser("validate", help="validate a result schema and raw paths")
    validate.add_argument("result", type=Path)
    validate.set_defaults(func=lambda args: validate_command(args))

    summary = subparsers.add_parser("summary", help="print a compact measured summary")
    summary.add_argument("result", type=Path)
    summary.set_defaults(func=lambda args: summary_command(args))

    args = parser.parse_args()
    return args.func(args)


def validate_command(args: argparse.Namespace) -> int:
    result = json.loads(args.result.read_text())
    errors = validate_result(result, args.result.resolve().parent)
    if errors:
        for error in errors:
            print(error, file=sys.stderr)
        return 1
    print("result schema: PASS")
    return 0


def summary_command(args: argparse.Namespace) -> int:
    result = json.loads(args.result.read_text())
    for name, candidate in result["candidates"].items():
        artifact = candidate["artifact"]["binary"]
        startup = candidate["startup"]
        idle = candidate["idle"]
        print(
            f"{name}: binary={artifact['size_bytes']} bytes; "
            f"startup p50={startup['p50_ms']:.2f} ms p95={startup['p95_ms']:.2f} ms; "
            f"idle RSS median={idle['rss_sum_kib']['median']} KiB; "
            f"idle CPU={idle['cpu_percent_one_core']:.3f}% of one core"
        )
    print("Windows/Linux: unverified; cold cache: blocked; GPU utilization: blocked")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
