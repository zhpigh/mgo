#!/usr/bin/env python3
"""Run the WP1 remediation validation gates with retained raw evidence."""

from __future__ import annotations

import hashlib
import json
import os
from pathlib import Path
import shlex
import subprocess
import sys
from datetime import datetime, timezone

ROOT = Path(__file__).resolve().parents[2]
RAW = ROOT / "reports" / "raw"
VECTORS = ROOT / "crates" / "mgo-protocol" / "test-vectors" / "phase1"
WP2_CHECKER = Path(
    os.path.expanduser(
        "~/orca/workspaces/mgo/fireworm/crates/mgo-conformance/tools/check_vectors.py"
    )
)
STAMP = "20261206"
PREFIX = "wp1-second-remediation-fixes"


def sha256(path: Path) -> str:
    digest = hashlib.sha256()
    with path.open("rb") as handle:
        for chunk in iter(lambda: handle.read(1024 * 1024), b""):
            digest.update(chunk)
    return digest.hexdigest()


def utc_now() -> str:
    return datetime.now(timezone.utc).isoformat()


def run_gate(name: str, command: list[str]) -> dict[str, object]:
    log_path = RAW / f"{PREFIX}-{name}-{STAMP}.log"
    metadata_path = RAW / f"{PREFIX}-{name}-{STAMP}.metadata.json"
    started_at = utc_now()
    rendered = shlex.join(command)
    print(f"$ {rendered}", flush=True)
    with log_path.open("w", encoding="utf-8") as log:
        log.write(f"$ {rendered}\n")
        log.flush()
        completed = subprocess.run(
            command,
            cwd=ROOT,
            env={
                **os.environ,
                "PYTHONDONTWRITEBYTECODE": "1",
                "PYTHONPYCACHEPREFIX": str(RAW / "python-pycache"),
            },
            stdout=log,
            stderr=subprocess.STDOUT,
            check=False,
        )
    metadata = {
        "command": rendered,
        "argv": command,
        "working_directory": str(ROOT),
        "started_at": started_at,
        "finished_at": utc_now(),
        "exit_status": completed.returncode,
        "log": str(log_path.relative_to(ROOT)),
        "log_sha256": sha256(log_path),
    }
    metadata_path.write_text(
        json.dumps(metadata, indent=2, sort_keys=True) + "\n", encoding="utf-8"
    )
    print(f"exit_status={completed.returncode} log={log_path.relative_to(ROOT)}", flush=True)
    return metadata


def run_determinism() -> dict[str, object]:
    before = sha256(VECTORS / "manifest.json")
    command = [
        sys.executable,
        "-I",
        str(VECTORS / "generate_phase1_matrices.py"),
    ]
    log_path = RAW / f"{PREFIX}-vector-determinism-{STAMP}.log"
    metadata_path = RAW / f"{PREFIX}-vector-determinism-{STAMP}.metadata.json"
    started_at = utc_now()
    rendered = shlex.join(command)
    output: list[str] = []
    statuses: list[int] = []
    with log_path.open("w", encoding="utf-8") as log:
        for pass_number in range(1):
            log.write(f"$ pass={pass_number + 1} {rendered}\n")
            log.flush()
            completed = subprocess.run(
                command,
                cwd=ROOT,
                env={
                **os.environ,
                "PYTHONDONTWRITEBYTECODE": "1",
                "PYTHONPYCACHEPREFIX": str(RAW / "python-pycache"),
            },
                stdout=log,
                stderr=subprocess.STDOUT,
                check=False,
            )
            statuses.append(completed.returncode)
            log.flush()
            output.append(f"pass={pass_number + 1} exit_status={completed.returncode}")
        after = sha256(VECTORS / "manifest.json")
        deterministic = statuses == [0] and before == after
        summary = [
            *output,
            f"before_manifest_sha256={before}",
            f"after_manifest_sha256={after}",
            f"deterministic={str(deterministic).lower()}",
        ]
        log.write("\n".join(summary) + "\n")
    metadata = {
        "command": f"deterministic regeneration with before/after comparison: {rendered}",
        "argv": command,
        "working_directory": str(ROOT),
        "started_at": started_at,
        "finished_at": utc_now(),
        "exit_status": 0 if deterministic else 1,
        "pass_exit_statuses": statuses,
        "before_manifest_sha256": before,
        "after_manifest_sha256": after,
        "deterministic": deterministic,
        "log": str(log_path.relative_to(ROOT)),
        "log_sha256": sha256(log_path),
    }
    metadata_path.write_text(
        json.dumps(metadata, indent=2, sort_keys=True) + "\n", encoding="utf-8"
    )
    print("\n".join(summary), flush=True)
    return metadata


def main() -> int:
    RAW.mkdir(parents=True, exist_ok=True)
    gates = [
        ("cargo-fmt-check", ["cargo", "fmt", "--all", "--", "--check"]),
        ("cargo-test-workspace", ["cargo", "test", "--workspace"]),
        (
            "cargo-clippy-workspace",
            ["cargo", "clippy", "--workspace", "--all-targets", "--", "-D", "warnings"],
        ),
        (
            "vector-check",
            [sys.executable, "-I", str(VECTORS / "check_vectors.py"), str(VECTORS)],
        ),
        (
            "wp2-checker",
            [sys.executable, "-I", str(WP2_CHECKER)],
        ),
    ]
    metadata = [run_gate(name, command) for name, command in gates]
    metadata.append(run_determinism())
    summary_path = RAW / f"{PREFIX}-validation-{STAMP}.json"
    all_passed = all(item["exit_status"] == 0 for item in metadata)
    summary_path.write_text(
        json.dumps(
            {
                "started_at": metadata[0]["started_at"],
                "finished_at": metadata[-1]["finished_at"],
                "all_passed": all_passed,
                "gates": metadata,
            },
            indent=2,
            sort_keys=True,
        )
        + "\n",
        encoding="utf-8",
    )
    print(f"summary={summary_path.relative_to(ROOT)}", flush=True)
    return 0 if all_passed else 1


if __name__ == "__main__":
    raise SystemExit(main())
