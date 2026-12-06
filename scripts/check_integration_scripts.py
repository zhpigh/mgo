#!/usr/bin/env python3
"""Integration-script count gate.

On 2026-12-07 an independent review of PR #19 found that
``.github/workflows/phase1-evidence.yml`` stated three different integration
script counts at once, and that its "mirror the justfile" header chain listed
nine behavioural scripts while the justfile ran eleven. Every one of those
numbers was typed by hand into prose, so nothing gated them and CI stayed green.

This gate derives the truth from the tree instead of restating it:

* the ``scripts=(...)`` array in the evidence workflow is the authoritative
  integration list;
* the behavioural scripts are that array minus ``harness.py`` (the workflow
  runs ``harness.py`` only as an import check);
* the harness importers are the files under ``tests/integration/`` whose own
  text contains ``from harness import``;
* ``source_drop_contract.py`` is a separate gate contract, in neither the array
  nor the justfile integration recipe;
* the justfile ``integration`` recipe is the behavioural list the workflow
  header chain must mirror, in the same order.

Structural invariants (workflow array vs justfile, file existence, harness as
an import check, the separate gate invocation) are checked on every run and
never depend on a stated number.

The stated counts are checked through a small machine-readable vocabulary block
in the workflow's header, because counts in English prose cannot be verified
without depending on word order. The block is deliberately minimal and the
prose around it still explains what each number counts::

    # integration-vocabulary:
    #   integration-array: <count of scripts=(...) entries>
    #   behavioural-scripts: <array entries minus harness.py>
    #   harness-importers: <tests/integration files importing harness>
    #   separate-gate: source_drop_contract.py

If the block is absent, the check does **not** silently pass the stated-count
part: it prints a loud NOT VERIFIED banner naming exactly what it could not
check, prints the values it computed for the coordinator to paste, and exits 0
so that a clean tree is not a red lane before the workflow change lands. Once
the block is present, any disagreement is a hard failure (exit 1) that names
both the stated and the computed value with the workflow line.

Exit codes: 0 verified, or structurally sound but stated counts not yet
machine-readable; 1 a computed value disagrees with the workflow; 2 cannot
verify (a source-of-truth file is missing or the block is malformed).
"""
from __future__ import annotations

import argparse
import re
import sys
from pathlib import Path

WORKFLOW = ".github/workflows/phase1-evidence.yml"
JUSTFILE = "justfile"
TESTS_DIR = "tests/integration"
HARNESS = "harness.py"
SEPARATE_GATE = "source_drop_contract.py"
VOCAB_MARKER = "integration-vocabulary:"

VOCAB_KEYS = (
    "integration-array",
    "behavioural-scripts",
    "harness-importers",
    "separate-gate",
)


class CannotVerify(Exception):
    """A source of truth is missing or unparseable, so the gate cannot run."""


def read_text(root: Path, relative: str) -> str:
    path = root / relative
    if not path.is_file():
        raise CannotVerify(f"missing required file: {relative}")
    try:
        return path.read_text(encoding="utf-8")
    except (OSError, UnicodeDecodeError) as error:  # pragma: no cover - defensive
        raise CannotVerify(f"cannot read {relative}: {error}") from error


def parse_workflow_array(workflow: str) -> tuple[list[str], int]:
    """Return the ``scripts=(...)`` entries and the line of the opening paren."""
    lines = workflow.splitlines()
    start = None
    for index, line in enumerate(lines):
        if re.match(r"\s*scripts=\(\s*$", line):
            start = index + 1
            opening = index + 1
            break
    if start is None:
        raise CannotVerify(f"{WORKFLOW}: no 'scripts=(' integration array found")

    entries: list[str] = []
    for index in range(start, len(lines)):
        stripped = lines[index].split("#", 1)[0].strip()
        if stripped == ")":
            if not entries:
                raise CannotVerify(f"{WORKFLOW}: integration array is empty")
            return entries, opening
        if stripped:
            entries.append(stripped)
    raise CannotVerify(f"{WORKFLOW}: integration array has no closing ')'")


def parse_justfile_integration(justfile: str) -> tuple[list[str], int]:
    """Return the justfile ``integration`` recipe's script basenames in order."""
    lines = justfile.splitlines()
    start = None
    for index, line in enumerate(lines):
        if line.strip() == "integration:" and not line.startswith((" ", "\t")):
            start = index + 1
            break
    if start is None:
        raise CannotVerify(f"{JUSTFILE}: no 'integration:' recipe found")

    scripts: list[str] = []
    for index in range(start, len(lines)):
        line = lines[index]
        if not line.strip():
            if scripts:
                break
            continue
        if not line.startswith((" ", "\t")):
            break
        match = re.match(r"\s*python3\s+tests/integration/(\S+\.py)\s*$", line)
        if match:
            scripts.append(match.group(1))
    if not scripts:
        raise CannotVerify(f"{JUSTFILE}: integration recipe runs no script")
    return scripts, start


def parse_header_chain(workflow: str) -> tuple[list[str], int]:
    """Parse the header's ``integration: a -> b -> c`` mirror chain.

    Returns the script names in chain order (the final gate contract keeps its
    ``(gate contract)`` marker stripped) and the starting line number.
    """
    lines = workflow.splitlines()
    start = None
    for index, line in enumerate(lines):
        body = line.lstrip()
        if body.startswith("#") and "integration:" in body:
            start = index
            break
    if start is None:
        raise CannotVerify(
            f"{WORKFLOW}: header carries no 'integration:' mirror chain"
        )

    chain: list[str] = []
    previous_ended_arrow = False
    for index in range(start, len(lines)):
        raw = lines[index]
        body = raw.strip()
        if not body.startswith("#"):
            break
        body = body[1:].strip()
        if index == start:
            body = body.split("integration:", 1)[1].strip()
        elif not previous_ended_arrow:
            break
        if not body:
            break
        previous_ended_arrow = body.endswith("->")
        for token in body.rstrip("-").split("->") if "->" in body else [body]:
            token = token.strip().rstrip("-").strip()
            if token:
                chain.append(token)
    if not chain:
        raise CannotVerify(f"{WORKFLOW}: 'integration:' header chain is empty")
    return chain, start + 1


def parse_vocabulary(workflow: str) -> tuple[dict[str, tuple[str, int]], int] | None:
    """Return the ``integration-vocabulary:`` block as key -> (value, line)."""
    lines = workflow.splitlines()
    start = None
    for index, line in enumerate(lines):
        if line.strip().lstrip("#").strip() == VOCAB_MARKER or (
            line.strip().startswith("#") and VOCAB_MARKER in line
        ):
            start = index + 1
            break
    if start is None:
        return None

    block: dict[str, tuple[str, int]] = {}
    for index in range(start, len(lines)):
        raw = lines[index]
        stripped = raw.strip()
        if not stripped.startswith("#"):
            break
        body = stripped[1:].strip()
        if not body:
            break
        match = re.match(r"([A-Za-z0-9_-]+):\s*(.+?)\s*$", body)
        if not match:
            break
        key, value = match.group(1), match.group(2)
        if key not in VOCAB_KEYS:
            # An unknown key ends the block; the missing-key check below then
            # reports the block as malformed instead of reading past it.
            break
        block[key] = (value, index + 1)

    missing = [key for key in VOCAB_KEYS if key not in block]
    if missing:
        raise CannotVerify(
            f"{WORKFLOW}: '{VOCAB_MARKER}' block is missing key(s): "
            + ", ".join(missing)
        )
    return block, start


def harness_importers(root: Path) -> list[str]:
    directory = root / TESTS_DIR
    if not directory.is_dir():
        raise CannotVerify(f"missing required directory: {TESTS_DIR}")
    importers: list[str] = []
    for path in sorted(directory.glob("*.py")):
        try:
            text = path.read_text(encoding="utf-8")
        except (OSError, UnicodeDecodeError) as error:  # pragma: no cover
            raise CannotVerify(f"cannot read {path.relative_to(root)}: {error}") from error
        if re.search(r"(?m)^\s*from\s+harness\s+import\b", text):
            importers.append(path.name)
    return importers


def format_names(names: list[str]) -> str:
    return "[" + ", ".join(names) + "]"


def stated_int(block: dict[str, tuple[str, int]], key: str) -> tuple[int, int, str]:
    raw, line = block[key]
    try:
        return int(raw), line, raw
    except ValueError:
        raise CannotVerify(
            f"{WORKFLOW}:{line}: '{key}' must be an integer, got {raw!r}"
        ) from None


def main() -> int:
    global WORKFLOW
    parser = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    parser.add_argument(
        "--root",
        type=Path,
        default=Path(__file__).resolve().parents[1],
        help="repository root (default: the checkout containing this script)",
    )
    parser.add_argument(
        "--workflow",
        default=WORKFLOW,
        help=f"path of the evidence workflow, relative to --root (default: {WORKFLOW})",
    )
    args = parser.parse_args()
    root = args.root.resolve()
    WORKFLOW = args.workflow

    try:
        workflow = read_text(root, args.workflow)
        justfile = read_text(root, JUSTFILE)
        array, array_line = parse_workflow_array(workflow)
        justfile_scripts, justfile_line = parse_justfile_integration(justfile)
        chain, chain_line = parse_header_chain(workflow)
        importers = harness_importers(root)
    except CannotVerify as error:
        print(f"check_integration_scripts: cannot verify: {error}", file=sys.stderr)
        return 2

    failures: list[str] = []

    def fail(message: str) -> None:
        failures.append(message)

    # --- Structural invariants: derived, no stated number involved. ---------
    behavioural = [script for script in array if script != HARNESS]

    if HARNESS not in array:
        fail(
            f"{WORKFLOW}:{array_line}: the integration array does not contain "
            f"{HARNESS}, so the import-check entry this gate subtracts is absent"
        )
    if array and array[0] != HARNESS:
        fail(
            f"{WORKFLOW}:{array_line}: the first array entry is {array[0]!r}; "
            f"expected {HARNESS!r} so behavioral = array minus the import check"
        )
    if HARNESS in justfile_scripts:
        fail(
            f"{JUSTFILE}:{justfile_line}: the integration recipe runs {HARNESS}; "
            "it is an import check, not a behavioural script"
        )
    if behavioural != justfile_scripts:
        only_array = [name for name in behavioural if name not in justfile_scripts]
        only_justfile = [name for name in justfile_scripts if name not in behavioural]
        fail(
            f"{WORKFLOW}:{array_line} array behavioural scripts "
            f"{format_names(behavioural)} != {JUSTFILE}:{justfile_line} "
            f"integration recipe {format_names(justfile_scripts)}"
            + (f"; only in array: {format_names(only_array)}" if only_array else "")
            + (
                f"; only in justfile: {format_names(only_justfile)}"
                if only_justfile
                else ""
            )
        )

    if SEPARATE_GATE in array:
        fail(
            f"{WORKFLOW}:{array_line}: {SEPARATE_GATE} is in the integration "
            "array; it is a separate gate contract, not a behavioural script"
        )
    if SEPARATE_GATE in justfile_scripts:
        fail(
            f"{JUSTFILE}:{justfile_line}: the integration recipe runs "
            f"{SEPARATE_GATE}; it is a separate gate contract"
        )

    integration_dir = root / TESTS_DIR
    if not (integration_dir / HARNESS).is_file():
        fail(f"{TESTS_DIR}/{HARNESS} is missing; the import check has no target")
    if not (integration_dir / SEPARATE_GATE).is_file():
        fail(f"{TESTS_DIR}/{SEPARATE_GATE} is missing; the separate gate has no contract")
    for name in array:
        if not (integration_dir / name).is_file():
            fail(f"{WORKFLOW}:{array_line}: array entry {name!r} has no file at {TESTS_DIR}/{name}")

    if 'if [ "${script}" = "harness.py" ]' not in workflow:
        fail(
            f"{WORKFLOW}: harness.py has no import-check branch; the reason for "
            "excluding it from the behavioural count is no longer stated in code"
        )
    if f"python3 tests/integration/{SEPARATE_GATE}" not in workflow:
        fail(f"{WORKFLOW}: the separate gate {SEPARATE_GATE} is not invoked")

    # --- Stated counts and the header mirror chain, once the vocabulary ----
    # --- block exists. The header chain is prose too: on a tree that has not
    # --- adopted the block it is exactly the drifted text this gate replaces,
    # --- so it is checked under the same condition and degrades loudly below.
    expected_chain = [name[:-3] for name in justfile_scripts] + [SEPARATE_GATE[:-3]]
    normalized_chain = [re.sub(r"\(.*?\)", "", token).strip() for token in chain]
    try:
        vocabulary = parse_vocabulary(workflow)
    except CannotVerify as error:
        print(f"check_integration_scripts: cannot verify: {error}", file=sys.stderr)
        return 2

    if vocabulary is not None:
        block, block_line = vocabulary
        gate_token = chain[-1] if chain else ""
        if "(" not in gate_token:
            fail(
                f"{WORKFLOW}:{chain_line}: header chain's last entry {gate_token!r} "
                "is not marked as the separate gate contract"
            )
        if normalized_chain != expected_chain:
            fail(
                f"{WORKFLOW}:{chain_line} header chain "
                f"{format_names(normalized_chain)} != justfile integration order "
                f"{format_names(expected_chain)}"
            )
        checks = (
            ("integration-array", len(array), "integration array entries"),
            ("behavioural-scripts", len(behavioural), "behavioural scripts"),
            ("harness-importers", len(importers), "harness importers"),
        )
        for key, computed, label in checks:
            try:
                stated, line, _ = stated_int(block, key)
            except CannotVerify as error:
                # A malformed value cannot be compared against the computed
                # count. The docstring promises exit 2 for a malformed block,
                # so it must not surface as an uncaught traceback (which would
                # exit 1 and read as a disagreement rather than "cannot
                # verify"). Name the file, the line and the offending value,
                # then report that the counts could not be verified.
                print(
                    f"check_integration_scripts: cannot verify: {error}", file=sys.stderr
                )
                return 2
            if stated != computed:
                fail(
                    f"{WORKFLOW}:{line}: '{key}' says {stated}, but the computed "
                    f"{label} count is {computed}"
                )
        stated_gate, gate_line = block["separate-gate"]
        if stated_gate != SEPARATE_GATE:
            fail(
                f"{WORKFLOW}:{gate_line}: 'separate-gate' says {stated_gate!r}, "
                f"but the separate gate contract is {SEPARATE_GATE!r}"
            )
    else:
        block_line = 0

    if failures:
        print(
            f"check_integration_scripts: {len(failures)} disagreement(s):",
            file=sys.stderr,
        )
        for message in failures:
            print(f"  - {message}", file=sys.stderr)
        return 1

    if vocabulary is None:
        # Deliberate degradation, never a silent pass: the structural checks
        # above passed, but the stated counts are still prose that this gate
        # could not read. Print exactly what was not verified and the block to
        # paste, then exit 0 so a clean tree is not a red lane before the
        # coordinator applies the workflow change.
        print(
            "check_integration_scripts: NOT VERIFIED — the stated-count block is "
            f"absent from {WORKFLOW}",
            file=sys.stderr,
        )
        print(
            "  Structural invariants (workflow array vs justfile, file existence,\n"
            "  harness import check, separate gate invocation) WERE verified and\n"
            "  passed. The integration script counts stated in the workflow's prose\n"
            "  were NOT checked, because there is no machine-readable block to read.\n"
            "  This is not a pass for those numbers.\n"
            "\n"
            "  Add the following block to the workflow header, near the existing\n"
            "  integration prose (the numbers are what this checkout computes):\n"
            "\n"
            f"    # {VOCAB_MARKER}\n"
            f"    #   integration-array: {len(array)}\n"
            f"    #   behavioural-scripts: {len(behavioural)}\n"
            f"    #   harness-importers: {len(importers)}\n"
            f"    #   separate-gate: {SEPARATE_GATE}\n"
            "\n"
            "  Then remove any hand-typed counts from the prose and re-run; the gate\n"
            "  hard-fails on the first disagreement once the block exists.\n"
            "  Do not register this gate in the trusted lane until the block lands.",
            file=sys.stderr,
        )
        return 0

    print(
        "check_integration_scripts: verified "
        f"integration-array={len(array)} behavioural-scripts={len(behavioural)} "
        f"harness-importers={len(importers)} separate-gate={SEPARATE_GATE} "
        f"(workflow block at line {block_line}, array at {array_line}, "
        f"justfile at {justfile_line}, header chain at {chain_line})"
    )
    return 0


if __name__ == "__main__":
    sys.exit(main())
