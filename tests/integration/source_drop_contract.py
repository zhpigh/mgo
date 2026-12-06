#!/usr/bin/env python3
"""Prove the source-drop gate rejects silent loss and fails closed.

``scripts/check_source_drop.py`` is only worth having if it catches the
2026-12-06 defect: a documented file that disappeared from the tree while the
documentation still promised it. This contract exercises the gate without
cargo, a build, or a device:

* the real tree must pass, and the gate must report how many paths it checked;
* a fixture missing one declared file must be rejected (exit 1), and the
  rejection must name the file and the feature that depended on it;
* a fixture with no declaration file must "cannot verify" (exit 2);
* a fixture whose declaration is unparseable must "cannot verify" (exit 2);
* a fixture whose declaration lists no features must "cannot verify" (exit 2),
  never a silent pass.

Fixtures are temporary trees built from the declaration; the real checkout is
never modified.
"""
import json
import sys

sys.dont_write_bytecode = True

import importlib.util
import subprocess
import tempfile
from pathlib import Path

ROOT = Path(__file__).resolve().parents[2]
GATE = ROOT / "scripts/check_source_drop.py"

SPEC = importlib.util.spec_from_file_location("check_source_drop", GATE)
MODULE = importlib.util.module_from_spec(SPEC)
SPEC.loader.exec_module(MODULE)

MANIFEST = ROOT / MODULE.MANIFEST


def run_gate(root: Path) -> subprocess.CompletedProcess:
    return subprocess.run(
        [sys.executable, str(GATE), "--root", str(root)],
        cwd=str(ROOT),
        capture_output=True,
        text=True,
        timeout=120,
    )


def real_manifest() -> dict:
    return json.loads(MANIFEST.read_text(encoding="utf-8"))


def build_fixture(destination: Path, document: dict) -> None:
    """Create every declared path in ``destination`` and write the declaration."""
    manifest = destination / MODULE.MANIFEST
    manifest.parent.mkdir(parents=True, exist_ok=True)
    manifest.write_text(json.dumps(document, indent=2) + "\n", encoding="utf-8")
    for feature in document["features"]:
        for declared in feature["paths"]:
            relative = declared.rstrip("/")
            source = ROOT / relative
            target = destination / relative
            if source.is_dir():
                target.mkdir(parents=True, exist_ok=True)
            else:
                target.parent.mkdir(parents=True, exist_ok=True)
                target.write_text("fixture\n", encoding="utf-8")


def fixture_dir(prefix: str) -> tempfile.TemporaryDirectory:
    return tempfile.TemporaryDirectory(prefix=prefix)


def main() -> None:
    passed = run_gate(ROOT)
    assert passed.returncode == 0, passed.stderr
    assert "verified" in passed.stdout, passed.stdout
    assert "declared paths" in passed.stdout, passed.stdout

    document = real_manifest()
    declared_paths = [
        declared
        for feature in document["features"]
        for declared in feature["paths"]
    ]
    missing_path = "crates/mgo-core/src/peer_ports.rs"
    assert missing_path in declared_paths, "the real declaration lost peer_ports.rs"
    missing_feature = next(
        feature["feature"]
        for feature in document["features"]
        if missing_path in feature["paths"]
    )

    with fixture_dir("source-drop-missing-file-") as tmp:
        fixture = Path(tmp)
        build_fixture(fixture, document)
        (fixture / missing_path).unlink()
        rejected = run_gate(fixture)
        assert rejected.returncode == 1, (rejected.returncode, rejected.stderr)
        assert missing_path in rejected.stderr, rejected.stderr
        assert missing_feature in rejected.stderr, rejected.stderr
        assert "missing declared path" in rejected.stderr, rejected.stderr

    with fixture_dir("source-drop-missing-declaration-") as tmp:
        fixture = Path(tmp)
        # No declaration file at all.
        rejected = run_gate(fixture)
        assert rejected.returncode == 2, (rejected.returncode, rejected.stderr)
        assert "cannot verify" in rejected.stderr, rejected.stderr
        assert "missing" in rejected.stderr, rejected.stderr

    with fixture_dir("source-drop-unparseable-declaration-") as tmp:
        fixture = Path(tmp)
        manifest = fixture / MODULE.MANIFEST
        manifest.parent.mkdir(parents=True, exist_ok=True)
        manifest.write_text("{ this is not json", encoding="utf-8")
        rejected = run_gate(fixture)
        assert rejected.returncode == 2, (rejected.returncode, rejected.stderr)
        assert "cannot verify" in rejected.stderr, rejected.stderr
        assert "not valid JSON" in rejected.stderr, rejected.stderr

    with fixture_dir("source-drop-empty-declaration-") as tmp:
        fixture = Path(tmp)
        build_fixture(fixture, {"schema": MODULE.SCHEMA, "features": []})
        rejected = run_gate(fixture)
        assert rejected.returncode == 2, (rejected.returncode, rejected.stderr)
        assert "cannot verify" in rejected.stderr, rejected.stderr
        assert "checks nothing must not pass" in rejected.stderr, rejected.stderr

    with fixture_dir("source-drop-wrong-schema-") as tmp:
        fixture = Path(tmp)
        build_fixture(
            fixture,
            {"schema": "mgo.source-drop-manifest/v999", "features": document["features"]},
        )
        rejected = run_gate(fixture)
        assert rejected.returncode == 2, (rejected.returncode, rejected.stderr)
        assert "cannot verify" in rejected.stderr, rejected.stderr
        assert "schema" in rejected.stderr, rejected.stderr

    print(
        "source drop contract: real tree verified; missing declared file, missing "
        "declaration, unparseable declaration, empty declaration and unknown "
        "schema all rejected"
    )


if __name__ == "__main__":
    main()
