#!/usr/bin/env python3
"""Phase 1 documentation gate.

Ported from the Phase 0 gate (commit 14e8aa515576ec56b869f790c0e5b23d538f0f1f)
and rewritten for the Phase 1 tree.

The Phase 0 checker required Phase 0-only documents (``README.md`` capability
levels, ``docs/device-capabilities.md``, ``docs/rsi.md`` and
``evidence/phase0-results.md``). Those documents are not part of the Phase 1
integration tree and this checker must never require them again. Instead it
requires the Phase 1 gate document and the Phase 1 sources that the gate
actually governs, and it pins the revised resource policy so that a retired
Phase 0 threshold cannot creep back into the documentation.

Exit codes: 0 when every requirement holds, 1 when a requirement fails.
"""
from __future__ import annotations

import sys
from pathlib import Path

ROOT = Path(__file__).resolve().parents[1]

FAILURES: list[str] = []


def require(condition: bool, message: str) -> None:
    if not condition:
        FAILURES.append(message)


def read_text(relative: str) -> str:
    path = ROOT / relative
    if not path.exists():
        FAILURES.append(f"missing required file: {relative}")
        return ""
    try:
        return path.read_text(encoding="utf-8")
    except (OSError, UnicodeDecodeError) as error:  # pragma: no cover - defensive
        FAILURES.append(f"cannot read {relative}: {error}")
        return ""


def require_all(text: str, needles: tuple[str, ...], label: str) -> None:
    for needle in needles:
        require(needle in text, f"{label} is missing: {needle!r}")


def forbid_all(text: str, needles: tuple[str, ...], label: str) -> None:
    for needle in needles:
        require(needle not in text, f"{label} still carries retired policy: {needle!r}")


GATE_DOC = "docs/quality-gate-phase1.md"

# The revised Phase 1 resource policy, as documented for reviewers.
GATE_DOC_REQUIRED = (
    "Phase 1",
    "MGO_RESOURCE_MODE=ci",
    "CARGO_BUILD_JOBS=2",
    "RUST_TEST_THREADS=2",
    "CMAKE_BUILD_PARALLEL_LEVEL=2",
    "MAKEFLAGS=-j2",
    "MGO_TASK_BUDGET_MIB",
    "256 MiB",
    "five minutes",
    "512 MiB",
    "25%",
    "12 GiB",
    "2x the remaining build-artifact budget",
    "heavy cap of 1",
    "just check",
    "just check-fast",
    "just test",
    "just build-daemon",
)

# Retired Phase 0 policy that must not be stated as current anywhere.
GATE_DOC_FORBIDDEN = (
    "75%",
    "20 GiB",
    "<10%",
    "Swap used **>75%**",
    "memory free **<10%**",
    "free space **<20 GiB**",
)

JUSTFILE_REQUIRED = (
    'export CARGO_BUILD_JOBS := "2"',
    'export RUST_TEST_THREADS := "2"',
    'export CMAKE_BUILD_PARALLEL_LEVEL := "2"',
    'export MAKEFLAGS := "-j2"',
    "python3 scripts/check_disk.py",
    "python3 scripts/check_resources.py",
    "cargo fmt --all -- --check",
    "cargo clippy --workspace --all-targets -- -D warnings",
    "cargo test --workspace --no-fail-fast -- --test-threads=2",
    "cargo test --workspace -- --ignored --test-threads=2",
    "python3 scripts/check_cross_target.py",
    "python3 scripts/check_docs.py",
    "python3 scripts/check_integration_scripts.py",
    "python3 scripts/check_skill_package.py",
    "python3 scripts/check_source_drop.py",
    "bash scripts/check_privacy.sh",
    "cargo build -p {{DAEMON_CRATE}} -p {{CLI_CRATE}} -p {{MCP_CRATE}}",
    "python3 tests/integration/daemon_smoke.py",
    "python3 tests/integration/stdio_contract.py",
    "python3 tests/integration/mock_contract.py",
    "python3 tests/integration/phone_api_contract.py",
    "python3 tests/integration/cli_contract.py",
    "python3 tests/integration/mcp_contract.py",
    "python3 tests/integration/failure_injection.py",
    "python3 tests/integration/disk_preflight_test.py",
    "python3 tests/integration/resource_preflight_test.py",
    "python3 tests/integration/skill_package_contract.py",
    "python3 tests/integration/sdk_contract.py",
)

# The Skill package and custom scripts are the surface a third party reads to
# drive mgo; their existence is a light-gate requirement. Their *contents* are
# checked against the code by scripts/check_skill_package.py.
SKILL_FILES = (
    "skills/mgo-device-control/SKILL.md",
    "skills/mgo-device-control/README.md",
    "skills/mgo-device-control/examples/ai-action.md",
    "skills/mgo-device-control/examples/discover-and-observe.md",
    "skills/mgo-device-control/examples/human-takeover-and-fence.md",
    "skills/mgo-device-control/examples/recover.md",
    "examples/scripts/README.md",
    "examples/scripts/submit-ai-operation.md",
    "examples/scripts/submit-human-operation.md",
    "examples/scripts/unknown-outcome-reconciliation.md",
)

WORKFLOW_REQUIRED = (
    'CARGO_BUILD_JOBS: "2"',
    'RUST_TEST_THREADS: "2"',
    'CMAKE_BUILD_PARALLEL_LEVEL: "2"',
    'MAKEFLAGS: "-j2"',
    "MGO_RESOURCE_MODE: ci",
    "MGO_TASK_BUDGET_MIB:",
    "head-check:",
    "merge-candidate:",
    "needs: head-check",
    "runs-on: ubuntu-latest",
    "checked_sha=",
    "merge_candidate_sha=",
)

PHASE1_CRATES = ("mgo-daemon", "mgo-cli", "mgo-mcp")

PHASE1_DOCS = (
    "docs/adr/0002-phase1-domain-wire-contract.md",
    "docs/quality-gate-phase1.md",
)

PHASE1_FIXTURES = (
    "crates/mgo-conformance/fixtures/connected-phone.json",
    "crates/mgo-conformance/fixtures/desktop-local.json",
    "crates/mgo-conformance/fixtures/paired-computer-daemon.json",
    "crates/mgo-conformance/fixtures/phone-local.json",
)

INTEGRATION_SCRIPTS = (
    "tests/integration/harness.py",
    "tests/integration/daemon_smoke.py",
    "tests/integration/stdio_contract.py",
    "tests/integration/mock_contract.py",
    "tests/integration/phone_api_contract.py",
    "tests/integration/desktop_api_contract.py",
    "tests/integration/cli_contract.py",
    "tests/integration/mcp_contract.py",
    "tests/integration/failure_injection.py",
    "tests/integration/disk_preflight_test.py",
    "tests/integration/resource_preflight_test.py",
    "tests/integration/skill_package_contract.py",
    "tests/integration/sdk_contract.py",
    "tests/integration/sdk_phone_socket_contract.py",
    "tests/integration/sdk_desktop_socket_contract.py",
)

# The source-drop gate is a separate light gate, not one of the behavioural
# contract scripts above; that count is derived and checked by
# scripts/check_integration_scripts.py. Its declaration and its own contract
# must be present, and the justfile must run the gate (checked through
# JUSTFILE_REQUIRED).
SOURCE_DROP_FILES = (
    "scripts/check_source_drop.py",
    "scripts/source_drop_manifest.json",
    "tests/integration/source_drop_contract.py",
)


def main() -> int:
    gate_doc = read_text(GATE_DOC)
    require_all(gate_doc, GATE_DOC_REQUIRED, GATE_DOC)
    forbid_all(gate_doc, GATE_DOC_FORBIDDEN, GATE_DOC)

    for relative in (
        PHASE1_DOCS + PHASE1_FIXTURES + INTEGRATION_SCRIPTS + SKILL_FILES
        + SOURCE_DROP_FILES
    ):
        require((ROOT / relative).exists(), f"missing required file: {relative}")

    justfile = read_text("justfile")
    require_all(justfile, JUSTFILE_REQUIRED, "justfile")

    workflow = read_text(".github/workflows/check.yml")
    require_all(workflow, WORKFLOW_REQUIRED, ".github/workflows/check.yml")

    cargo = read_text("Cargo.toml")
    for crate in PHASE1_CRATES:
        require(
            f'"crates/{crate}"' in cargo,
            f"workspace manifest does not select crate: crates/{crate}",
        )

    gitignore = read_text(".gitignore")
    require_all(
        gitignore,
        ("/target", ".DS_Store", "*.log", ".env"),
        ".gitignore",
    )

    if FAILURES:
        for failure in FAILURES:
            print(f"docs gate: {failure}", file=sys.stderr)
        return 1
    print(
        "docs gate: Phase 1 gate document, revised resource policy, justfile stages, "
        "workflow evidence and Phase 1 fixtures present"
    )
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
