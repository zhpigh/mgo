#!/usr/bin/env python3
"""Source-drop gate.

On 2026-12-06 the Phase 1 bulk commit ``b27cf58`` was made from a stale
snapshot of the tree and silently dropped source that the tree's own
documentation still promises: ``crates/mgo-daemon/src/http.rs`` (the browser
console / loopback HTTP server) was deleted, and two shared crate roots were
reverted to an older version. Nothing failed, because no gate knew which files
a documented feature depends on.

Comparing against a moving git ref cannot solve this: the baseline ref moves,
and some deletions are deliberate. This gate is declaration-driven instead.
``scripts/source_drop_manifest.json`` binds each documented feature to the
paths it needs, and the gate verifies those paths exist in the working tree.
A missing path fails and names the feature that depended on it.

The gate fails closed. If the declaration file is missing, unparseable, has an
unknown schema, names no features, or names no paths, the gate exits 2
("cannot verify") rather than passing. A gate that checks nothing must never
look like a gate that checked everything; the privacy gate (which prints its
scan count and fails when it scans zero files) is the precedent.

Exit codes: 0 verified, 1 a declared path is missing, 2 cannot verify.
"""
from __future__ import annotations

import argparse
import json
import sys
from pathlib import Path, PurePosixPath

MANIFEST = "scripts/source_drop_manifest.json"
SCHEMA = "mgo.source-drop-manifest/v1"


class CannotVerify(Exception):
    """The gate could not read a declaration it can trust."""


def load_declarations(root: Path) -> tuple[list[tuple[str, list[str], list[str]]], int]:
    """Return ([(feature, documented_at, paths)], declared_path_count)."""
    manifest_path = root / MANIFEST
    if not manifest_path.is_file():
        raise CannotVerify(f"declaration file {MANIFEST} is missing")
    try:
        text = manifest_path.read_text(encoding="utf-8")
    except (OSError, UnicodeDecodeError) as error:
        raise CannotVerify(f"cannot read {MANIFEST}: {error}") from error
    try:
        document = json.loads(text)
    except json.JSONDecodeError as error:
        raise CannotVerify(f"{MANIFEST} is not valid JSON: {error}") from error

    if not isinstance(document, dict):
        raise CannotVerify(f"{MANIFEST} must be a JSON object")
    if document.get("schema") != SCHEMA:
        raise CannotVerify(
            f"{MANIFEST} schema is {document.get('schema')!r}, expected {SCHEMA!r}"
        )
    features = document.get("features")
    if not isinstance(features, list):
        raise CannotVerify(f"{MANIFEST} must carry a 'features' list")
    if not features:
        raise CannotVerify(
            f"{MANIFEST} declares no features; a gate that checks nothing must "
            "not pass"
        )

    declarations: list[tuple[str, list[str], list[str]]] = []
    seen_features: set[str] = set()
    seen_paths: set[str] = set()
    declared_path_count = 0
    for index, entry in enumerate(features):
        label = f"{MANIFEST} feature #{index + 1}"
        if not isinstance(entry, dict):
            raise CannotVerify(f"{label} must be a JSON object")
        feature = entry.get("feature")
        if not isinstance(feature, str) or not feature.strip():
            raise CannotVerify(f"{label} has no non-empty 'feature' name")
        feature = feature.strip()
        if feature in seen_features:
            raise CannotVerify(f"{label} repeats feature name {feature!r}")
        seen_features.add(feature)

        documented_at = entry.get("documented_at")
        if (
            not isinstance(documented_at, list)
            or not documented_at
            or not all(isinstance(item, str) and item.strip() for item in documented_at)
        ):
            raise CannotVerify(
                f"feature {feature!r} must carry a non-empty 'documented_at' list"
            )

        paths = entry.get("paths")
        if not isinstance(paths, list) or not paths:
            raise CannotVerify(
                f"feature {feature!r} must carry a non-empty 'paths' list"
            )
        normalized: list[str] = []
        for raw_path in paths:
            if not isinstance(raw_path, str) or not raw_path.strip():
                raise CannotVerify(f"feature {feature!r} has an empty path")
            declared = raw_path.strip()
            relative = PurePosixPath(declared.rstrip("/"))
            if (
                relative.is_absolute()
                or not relative.parts
                or ".." in relative.parts
                or "." in relative.parts
            ):
                raise CannotVerify(
                    f"feature {feature!r} declares an unsafe or empty path "
                    f"{declared!r}; only repository-relative paths are allowed"
                )
            if declared in seen_paths:
                raise CannotVerify(f"path {declared!r} is declared more than once")
            seen_paths.add(declared)
            normalized.append(declared)
            declared_path_count += 1
        declarations.append((feature, [item.strip() for item in documented_at], normalized))

    if declared_path_count == 0:
        raise CannotVerify(
            f"{MANIFEST} declares no paths; a gate that checks nothing must not pass"
        )
    return declarations, declared_path_count


def check(root: Path) -> int:
    declarations, declared_path_count = load_declarations(root)
    print(
        f"source drop gate: {MANIFEST}: {len(declarations)} features, "
        f"{declared_path_count} declared paths"
    )

    failures: list[str] = []
    for feature, documented_at, paths in declarations:
        for declared in paths:
            target = root / declared.rstrip("/")
            if not target.exists():
                failures.append(
                    f'missing declared path: {declared} (feature "{feature}", '
                    f"documented at {', '.join(documented_at)})"
                )

    if failures:
        for failure in failures:
            print(f"source drop gate: {failure}", file=sys.stderr)
        print(
            f"source drop gate: {len(failures)} of {declared_path_count} declared "
            "paths are missing from the working tree",
            file=sys.stderr,
        )
        return 1

    print(
        f"source drop gate: verified {declared_path_count} declared paths across "
        f"{len(declarations)} documented features exist in the working tree"
    )
    return 0


def main(argv: list[str] | None = None) -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument(
        "--root",
        default=str(Path(__file__).resolve().parents[1]),
        help="repository root to validate (default: this checkout)",
    )
    args = parser.parse_args(argv)
    root = Path(args.root).resolve()
    try:
        return check(root)
    except CannotVerify as error:
        print(f"source drop gate: cannot verify: {error}", file=sys.stderr)
        return 2


if __name__ == "__main__":
    sys.dont_write_bytecode = True
    raise SystemExit(main())
