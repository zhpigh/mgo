#!/usr/bin/env python3
"""Prove the skill-package checker rejects drift.

``scripts/check_skill_package.py`` is only worth having if it catches a stale
name. This script exercises it without cargo, a build, or a device:

* the real tree must pass;
* a fixture whose SKILL.md names an MCP tool that does not exist must be
  rejected, and the rejection must name the bad tool;
* a fixture whose script recipe uses a CLI flag that the parser does not accept
  must be rejected;
* a fixture whose MCP source cannot be parsed must report "cannot verify"
  (exit 2), never a silent pass;
* the same drift checks apply to the desktop-direction tools, commands and
  daemon flags.

Fixtures are temporary copies; the real checkout is never modified.
"""
import sys

sys.dont_write_bytecode = True

import importlib.util
import shutil
import subprocess
import tempfile
from pathlib import Path

ROOT = Path(__file__).resolve().parents[2]
CHECKER = ROOT / "scripts/check_skill_package.py"

SPEC = importlib.util.spec_from_file_location("check_skill_package", CHECKER)
MODULE = importlib.util.module_from_spec(SPEC)
SPEC.loader.exec_module(MODULE)

FIXTURE_FILES = tuple(sorted(set(MODULE.REQUIRED_FILES + MODULE.SOURCE_FILES)))


def run_checker(root: Path) -> subprocess.CompletedProcess:
    return subprocess.run(
        [sys.executable, str(CHECKER), "--root", str(root)],
        cwd=str(ROOT),
        capture_output=True,
        text=True,
        timeout=120,
    )


def build_fixture(destination: Path) -> None:
    for relative in FIXTURE_FILES:
        source = ROOT / relative
        target = destination / relative
        target.parent.mkdir(parents=True, exist_ok=True)
        shutil.copyfile(source, target)


def main() -> None:
    passed = run_checker(ROOT)
    assert passed.returncode == 0, passed.stderr
    assert "verified against the code" in passed.stdout, passed.stdout

    with tempfile.TemporaryDirectory(prefix="skill-package-wrong-tool-") as tmp:
        fixture = Path(tmp)
        build_fixture(fixture)
        skill = fixture / "skills/mgo-device-control/SKILL.md"
        text = skill.read_text(encoding="utf-8")
        bad_tool = "mgo_phase1_dispatch_never"
        assert "mgo_phase1_dispatch_next" in text
        skill.write_text(
            text.replace("mgo_phase1_dispatch_next", bad_tool), encoding="utf-8"
        )
        rejected = run_checker(fixture)
        assert rejected.returncode == 1, (rejected.returncode, rejected.stderr)
        assert bad_tool in rejected.stderr, rejected.stderr
        assert "not in the --phase1 server" in rejected.stderr, rejected.stderr

    with tempfile.TemporaryDirectory(prefix="skill-package-default-tool-") as tmp:
        fixture = Path(tmp)
        build_fixture(fixture)
        skill = fixture / "skills/mgo-device-control/SKILL.md"
        text = skill.read_text(encoding="utf-8")
        default_tool = "mgo_list_devices"
        assert "mgo_phase1_capabilities" in text
        skill.write_text(
            text.replace("mgo_phase1_capabilities", default_tool), encoding="utf-8"
        )
        rejected = run_checker(fixture)
        assert rejected.returncode == 1, (rejected.returncode, rejected.stderr)
        assert default_tool in rejected.stderr, rejected.stderr
        assert "exists only in the default server" in rejected.stderr, rejected.stderr

    with tempfile.TemporaryDirectory(prefix="skill-package-wrong-flag-") as tmp:
        fixture = Path(tmp)
        build_fixture(fixture)
        recipe = fixture / "examples/scripts/unknown-outcome-reconciliation.md"
        text = recipe.read_text(encoding="utf-8")
        bad_flag = "--api-verison"
        assert "--api-version" in text
        recipe.write_text(text.replace("--api-version", bad_flag), encoding="utf-8")
        rejected = run_checker(fixture)
        assert rejected.returncode == 1, (rejected.returncode, rejected.stderr)
        assert bad_flag in rejected.stderr, rejected.stderr

    with tempfile.TemporaryDirectory(prefix="skill-package-wrong-command-") as tmp:
        fixture = Path(tmp)
        build_fixture(fixture)
        skill = fixture / "skills/mgo-device-control/SKILL.md"
        text = skill.read_text(encoding="utf-8")
        assert "mgo phase1 dispatch-next" in text
        skill.write_text(
            text.replace("mgo phase1 dispatch-next", "mgo phase1 dispatch-nexxt", 1),
            encoding="utf-8",
        )
        rejected = run_checker(fixture)
        assert rejected.returncode == 1, (rejected.returncode, rejected.stderr)
        assert "dispatch-nexxt" in rejected.stderr, rejected.stderr
        assert "is not in from_name()" in rejected.stderr, rejected.stderr

    with tempfile.TemporaryDirectory(prefix="skill-package-wrong-version-") as tmp:
        fixture = Path(tmp)
        build_fixture(fixture)
        skill = fixture / "skills/mgo-device-control/SKILL.md"
        text = skill.read_text(encoding="utf-8")
        assert "WP1 protocol **1.0**" in text
        skill.write_text(
            text.replace("WP1 protocol **1.0**", "WP1 protocol **1.1**", 1),
            encoding="utf-8",
        )
        rejected = run_checker(fixture)
        assert rejected.returncode == 1, (rejected.returncode, rejected.stderr)
        assert "ProtocolVersion::CURRENT" in rejected.stderr, rejected.stderr

    with tempfile.TemporaryDirectory(prefix="skill-package-wrong-desktop-tool-") as tmp:
        fixture = Path(tmp)
        build_fixture(fixture)
        skill = fixture / "skills/mgo-device-control/SKILL.md"
        text = skill.read_text(encoding="utf-8")
        bad_tool = "mgo_desktop_human_takeover_never"
        assert "mgo_desktop_human_takeover" in text
        skill.write_text(
            text.replace("mgo_desktop_human_takeover", bad_tool, 1), encoding="utf-8"
        )
        rejected = run_checker(fixture)
        assert rejected.returncode == 1, (rejected.returncode, rejected.stderr)
        assert bad_tool in rejected.stderr, rejected.stderr
        assert "not in the --desktop server" in rejected.stderr, rejected.stderr

    with tempfile.TemporaryDirectory(prefix="skill-package-wrong-desktop-command-") as tmp:
        fixture = Path(tmp)
        build_fixture(fixture)
        example = fixture / "skills/mgo-device-control/examples/desktop-direction.md"
        text = example.read_text(encoding="utf-8")
        assert "mgo desktop connect" in text
        example.write_text(
            text.replace("mgo desktop connect", "mgo desktop connekt", 1),
            encoding="utf-8",
        )
        rejected = run_checker(fixture)
        assert rejected.returncode == 1, (rejected.returncode, rejected.stderr)
        assert "connekt" in rejected.stderr, rejected.stderr
        assert "is not in DESKTOP_COMMANDS" in rejected.stderr, rejected.stderr

    with tempfile.TemporaryDirectory(prefix="skill-package-wrong-desktop-flag-") as tmp:
        fixture = Path(tmp)
        build_fixture(fixture)
        example = fixture / "skills/mgo-device-control/examples/desktop-direction.md"
        text = example.read_text(encoding="utf-8")
        bad_flag = "--desktop-stor"
        assert "--desktop-store" in text
        example.write_text(
            text.replace("--desktop-store", bad_flag, 1), encoding="utf-8"
        )
        rejected = run_checker(fixture)
        assert rejected.returncode == 1, (rejected.returncode, rejected.stderr)
        assert bad_flag in rejected.stderr, rejected.stderr

    with tempfile.TemporaryDirectory(prefix="skill-package-unparseable-") as tmp:
        fixture = Path(tmp)
        build_fixture(fixture)
        (fixture / "crates/mgo-mcp/src/phase1.rs").write_text(
            "// tool surface deliberately removed\n", encoding="utf-8"
        )
        rejected = run_checker(fixture)
        assert rejected.returncode == 2, (rejected.returncode, rejected.stderr)
        assert "cannot verify" in rejected.stderr, rejected.stderr

    print(
        "skill package contract: real tree verified; wrong tool name, default-mode "
        "tool name, wrong CLI command, wrong CLI flag, wrong version pin, wrong "
        "desktop tool, wrong desktop command, wrong desktop daemon flag and "
        "unparseable source all rejected"
    )


if __name__ == "__main__":
    main()
