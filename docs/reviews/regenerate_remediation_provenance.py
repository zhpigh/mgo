#!/usr/bin/env python3
"""Regenerate and verify the exact WP1 remediation file-set provenance.

The changed list deliberately omits the replacement manifest hash. The final
manifest covers the changed list, so putting that hash in the list would create
a circular hash dependency. The machine-readable summary likewise omits both
derived-artifact hashes; their exact values are printed after final verification.
"""

from __future__ import annotations

import hashlib
import json
from pathlib import Path, PurePosixPath
import sys

ROOT = Path(__file__).resolve().parents[2]
MANIFEST = ROOT / "docs" / "reviews" / "wp1-final-file-set-sha256.txt"
CHANGED = ROOT / "docs" / "reviews" / "wp1-final-changed-files-sha256.txt"
BLOCKED_BASELINE = (
    ROOT / "reports" / "raw" / "wp1-blocked-second-remediation-candidate-snapshot.sha256"
)
BLOCKED_CHANGED_BASELINE = (
    ROOT / "reports" / "raw" / "wp1-blocked-second-remediation-changed-files-snapshot.sha256"
)
BLOCKED_MANIFEST_SHA256 = "57b95db576e247821f6398d331a69b41f0ec0603efdd56594dffca359d7bae3f"
BLOCKED_CHANGED_SHA256 = "86d185df50a9175baf5c955b836b72e89576e71ff3d4cc2b5f31b2a269ed9551"
MANIFEST_RELATIVE = MANIFEST.relative_to(ROOT).as_posix()
CHANGED_RELATIVE = CHANGED.relative_to(ROOT).as_posix()


def sha256(path: Path) -> str:
    digest = hashlib.sha256()
    with path.open("rb") as handle:
        for chunk in iter(lambda: handle.read(1024 * 1024), b""):
            digest.update(chunk)
    return digest.hexdigest()


def validate_digest(digest: str, context: str) -> None:
    if len(digest) != 64 or any(character not in "0123456789abcdef" for character in digest):
        raise ValueError(f"{context}: malformed SHA-256 {digest!r}")


def validate_relative_path(name: str, context: str) -> None:
    relative = PurePosixPath(name)
    if (
        relative.is_absolute()
        or ".." in relative.parts
        or "." in relative.parts
        or relative.as_posix() != name
    ):
        raise ValueError(f"{context}: unsafe path {name!r}")


def parse_manifest(path: Path) -> dict[str, str]:
    entries: dict[str, str] = {}
    for line_number, line in enumerate(path.read_text(encoding="utf-8").splitlines(), 1):
        if not line.strip() or line.startswith("#"):
            continue
        fields = line.split("  ", 1)
        context = f"{path}:{line_number}"
        if len(fields) != 2:
            raise ValueError(f"{context}: malformed manifest line")
        digest, name = fields
        validate_digest(digest, context)
        validate_relative_path(name, context)
        if name in entries:
            raise ValueError(f"{context}: duplicate path {name}")
        entries[name] = digest
    return entries


def is_excluded(path: Path) -> bool:
    relative = path.relative_to(ROOT)
    return (
        relative.as_posix() == MANIFEST_RELATIVE
        or "target" in relative.parts
        or ".agent" in relative.parts
        or ".git" in relative.parts
    )


def collect_files() -> list[Path]:
    files: list[Path] = []
    root_resolved = ROOT.resolve()
    for path in ROOT.rglob("*"):
        if not path.is_file() or is_excluded(path):
            continue
        try:
            path.resolve().relative_to(root_resolved)
        except ValueError as error:
            raise ValueError(f"file escapes workspace: {path}") from error
        files.append(path)
    return sorted(files, key=lambda path: path.relative_to(ROOT).as_posix())


def current_hashes() -> dict[str, str]:
    return {
        path.relative_to(ROOT).as_posix(): sha256(path) for path in collect_files()
    }


def delta(
    previous: dict[str, str], current: dict[str, str]
) -> tuple[list[str], list[str], list[str]]:
    added = sorted(set(current) - set(previous))
    changed = sorted(
        name for name in set(current) & set(previous) if current[name] != previous[name]
    )
    removed = sorted(set(previous) - set(current))
    return added, changed, removed


def verify_current(entries: dict[str, str]) -> dict[str, object]:
    problems: list[str] = []
    for name, expected in entries.items():
        path = ROOT / name
        if not path.is_file():
            problems.append(f"missing:{name}")
        elif sha256(path) != expected:
            problems.append(f"mismatch:{name}")
    actual = set(current_hashes())
    problems.extend(f"unexpected:{name}" for name in sorted(actual - set(entries)))
    problems.extend(f"omitted:{name}" for name in sorted(set(entries) - actual))
    return {
        "entries": len(entries),
        "unique": len(set(entries)),
        "missing": sum(item.startswith("missing:") for item in problems),
        "mismatches": sum(item.startswith("mismatch:") for item in problems),
        "problems": problems,
    }


def render_manifest(entries: dict[str, str]) -> str:
    return "".join(f"{entries[name]}  {name}\n" for name in sorted(entries))


def render_changed(
    previous: dict[str, str],
    current: dict[str, str],
    added: list[str],
    changed: list[str],
    removed: list[str],
) -> str:
    lines = [
        "# Changed/added/removed files relative to the blocked second-remediation candidate",
        f"# Superseded manifest SHA-256: {BLOCKED_MANIFEST_SHA256}",
        f"# Superseded changed-list SHA-256: {BLOCKED_CHANGED_SHA256}",
        f"# Preserved baseline snapshot SHA-256: {sha256(BLOCKED_BASELINE)}",
        "# The replacement manifest hash is omitted to avoid a circular hash dependency.",
        "# The final manifest covers this list; this list excludes only itself.",
        "",
        "# Added",
    ]
    lines.extend(f"{current[name]}  {name}" for name in added)
    lines.extend(["", "# Changed"])
    lines.extend(f"{current[name]}  {name}" for name in changed)
    lines.extend(["", "# Removed"])
    lines.extend(f"{previous[name]}  {name}" for name in removed)
    return "\n".join(lines) + "\n"


def parse_changed(path: Path) -> dict[str, dict[str, str]]:
    sections: dict[str, dict[str, str]] = {"added": {}, "changed": {}, "removed": {}}
    section: str | None = None
    for line_number, line in enumerate(path.read_text(encoding="utf-8").splitlines(), 1):
        if line in {"# Added", "# Changed", "# Removed"}:
            section = line[2:].lower()
            continue
        if not line.strip() or line.startswith("#"):
            continue
        if section is None:
            raise ValueError(f"{path}:{line_number}: entry before section")
        fields = line.split("  ", 1)
        context = f"{path}:{line_number}"
        if len(fields) != 2:
            raise ValueError(f"{context}: malformed changed-list line")
        digest, name = fields
        validate_digest(digest, context)
        validate_relative_path(name, context)
        if name in sections[section]:
            raise ValueError(f"{context}: duplicate path {name} in {section}")
        sections[section][name] = digest
    return sections


def verify_changed(
    previous: dict[str, str],
    current: dict[str, str],
    added: list[str],
    changed: list[str],
    removed: list[str],
) -> dict[str, object]:
    sections = parse_changed(CHANGED)
    expected = {
        "added": {name: current[name] for name in added},
        "changed": {name: current[name] for name in changed},
        "removed": {name: previous[name] for name in removed},
    }
    problems: list[str] = []
    all_names: set[str] = set()
    for section in ("added", "changed", "removed"):
        if sections[section] != expected[section]:
            problems.append(f"section_mismatch:{section}")
        duplicate_names = all_names & set(sections[section])
        problems.extend(f"duplicate_across_sections:{name}" for name in sorted(duplicate_names))
        all_names.update(sections[section])
    for name in added + changed:
        path = ROOT / name
        if not path.is_file() or sha256(path) != current[name]:
            problems.append(f"current_mismatch:{name}")
    for name in removed:
        if (ROOT / name).exists():
            problems.append(f"removed_still_present:{name}")
    return {
        "entries": len(added) + len(changed),
        "removed_entries": len(removed),
        "problems": problems,
    }


def main() -> int:
    if not BLOCKED_BASELINE.is_file():
        raise SystemExit(f"Missing preserved blocked baseline: {BLOCKED_BASELINE}")
    if sha256(BLOCKED_BASELINE) != BLOCKED_MANIFEST_SHA256:
        raise SystemExit(
            "Refusing to regenerate provenance: preserved baseline does not match "
            f"blocked manifest {BLOCKED_MANIFEST_SHA256}"
        )
    if not BLOCKED_CHANGED_BASELINE.is_file():
        raise SystemExit(f"Missing preserved blocked changed list: {BLOCKED_CHANGED_BASELINE}")
    if sha256(BLOCKED_CHANGED_BASELINE) != BLOCKED_CHANGED_SHA256:
        raise SystemExit(
            "Refusing to regenerate provenance: preserved changed list does not match "
            f"blocked changed-list hash {BLOCKED_CHANGED_SHA256}"
        )
    previous = parse_manifest(BLOCKED_BASELINE)
    if len(previous) != 156:
        raise SystemExit(f"Blocked baseline has {len(previous)} entries; expected 156")

    initial_current = current_hashes()
    added, changed, removed = delta(previous, initial_current)
    if CHANGED_RELATIVE not in set(added) | set(changed):
        raise SystemExit("Changed list is not classified as added or changed")
    listed_added = [name for name in added if name != CHANGED_RELATIVE]
    listed_changed = [name for name in changed if name != CHANGED_RELATIVE]

    stamp = sys.argv[1] if len(sys.argv) > 1 else "20261206"
    summary_path = ROOT / "reports" / "raw" / f"wp1-second-remediation-fixes-provenance-{stamp}.json"
    planned_current = current_hashes()
    planned_verification = verify_current(planned_current)
    summary = {
        "root": str(ROOT),
        "excluded": [MANIFEST_RELATIVE, "target/**", ".agent/**", ".git"],
        "manifest": MANIFEST_RELATIVE,
        "manifest_verification": planned_verification,
        "changed_list": CHANGED_RELATIVE,
        "changed_list_verification": {
            "entries": len(listed_added) + len(listed_changed),
            "removed_entries": len(removed),
            "problems": [],
        },
        "changed_list_self_excluded": True,
        "blocked_baseline": BLOCKED_BASELINE.relative_to(ROOT).as_posix(),
        "blocked_baseline_sha256": BLOCKED_MANIFEST_SHA256,
        "blocked_changed_baseline": BLOCKED_CHANGED_BASELINE.relative_to(ROOT).as_posix(),
        "blocked_changed_baseline_sha256": BLOCKED_CHANGED_SHA256,
        "previous_changed_list_sha256": BLOCKED_CHANGED_SHA256,
        "added": len(listed_added),
        "changed": len(listed_changed),
        "removed": len(removed),
        "peer_ports_sha256": planned_current["crates/mgo-core/src/peer_ports.rs"],
        "derived_hash_policy": (
            "Final manifest and changed-list SHA-256 values are omitted here to avoid "
            "circular hashing and are printed after final verification."
        ),
    }
    summary_path.write_text(
        json.dumps(summary, indent=2, sort_keys=True) + "\n", encoding="utf-8"
    )

    # The changed list covers the just-written summary but excludes itself.
    current = current_hashes()
    added, changed, removed = delta(previous, current)
    listed_added = [name for name in added if name != CHANGED_RELATIVE]
    listed_changed = [name for name in changed if name != CHANGED_RELATIVE]
    CHANGED.write_text(
        render_changed(previous, current, listed_added, listed_changed, removed),
        encoding="utf-8",
    )

    # The manifest is the final authoritative artifact and covers every other
    # included file, including the changed list and machine-readable summary.
    current = current_hashes()
    final_added, final_changed, final_removed = delta(previous, current)
    if (final_added, final_changed, final_removed) != (added, changed, removed):
        raise SystemExit("Changed-file classification changed while rendering provenance")
    listed_added = [name for name in final_added if name != CHANGED_RELATIVE]
    listed_changed = [name for name in final_changed if name != CHANGED_RELATIVE]
    MANIFEST.write_text(render_manifest(current), encoding="utf-8")

    manifest_entries = parse_manifest(MANIFEST)
    manifest_verification = verify_current(manifest_entries)
    changed_verification = verify_changed(
        previous, current, listed_added, listed_changed, final_removed
    )
    if manifest_entries != current:
        manifest_verification["problems"].append("manifest_set_mismatch")
    if summary["manifest_verification"] != manifest_verification:
        manifest_verification["problems"].append("summary_verification_mismatch")
    if summary["changed_list_verification"] != changed_verification:
        changed_verification["problems"].append("summary_verification_mismatch")

    report = {
        "root": str(ROOT),
        "excluded": [MANIFEST_RELATIVE, "target/**", ".agent/**", ".git"],
        "manifest": MANIFEST_RELATIVE,
        "manifest_sha256": sha256(MANIFEST),
        "manifest_verification": manifest_verification,
        "changed_list": CHANGED_RELATIVE,
        "changed_list_sha256": sha256(CHANGED),
        "changed_list_verification": changed_verification,
        "blocked_baseline": BLOCKED_BASELINE.relative_to(ROOT).as_posix(),
        "blocked_baseline_sha256": BLOCKED_MANIFEST_SHA256,
        "blocked_changed_baseline": BLOCKED_CHANGED_BASELINE.relative_to(ROOT).as_posix(),
        "blocked_changed_baseline_sha256": BLOCKED_CHANGED_SHA256,
        "previous_changed_list_sha256": BLOCKED_CHANGED_SHA256,
        "added": len(listed_added),
        "changed": len(listed_changed),
        "removed": len(final_removed),
        "changed_list_self_excluded": True,
        "peer_ports_sha256": current["crates/mgo-core/src/peer_ports.rs"],
    }
    print(json.dumps(report, indent=2, sort_keys=True))
    return (
        0
        if not manifest_verification["problems"] and not changed_verification["problems"]
        else 1
    )


if __name__ == "__main__":
    raise SystemExit(main())
