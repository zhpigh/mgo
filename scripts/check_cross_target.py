#!/usr/bin/env python3
"""Compile-check the target-gated crates for the platforms CI does not run.

The hosted lane runs on ubuntu-latest. That compiles the Linux modules and
leaves every `cfg(target_os = "windows")` and `cfg(target_os = "macos")` module
uncompiled, so a broken import, a renamed FFI symbol or a signature that does
not exist on another target passes the lane green and reaches a merge.

This script closes that gap. It compiles *and lints* the target-gated crates
for a target the lane never builds and reports one honest result per target.
Both stages are needed: a `cfg`-gated module whose code is unreachable on the
foreign target leaves dead code behind, which `cargo check` tolerates and
`cargo clippy -- -D warnings` rejects.

What it proves and what it does not:

* It proves the crate **compiles and lints clean** for that target: the code
  is type-correct against that target's standard library and its target-gated
  modules, and it carries no dead code there.
* It does **not** prove anything about behaviour on that platform. A green
  result here is "compiles for this target", never "verified on this host".
  Only a real observation on a named machine can make that claim, and that
  claim belongs in `evidence/`, not here.

No device, network service, credential or account is used. Nothing is built
for execution: only `cargo check` runs, so no artifact of the foreign target
is produced.

The check is skipped, not silently passed, when the toolchain for a target is
not installed. A skip is reported as a skip so the evidence names what was and
was not covered.
"""
from __future__ import annotations

import json
import os
import shutil
import subprocess
import sys
from pathlib import Path

ROOT = Path(__file__).resolve().parents[1]

# (target triple, crate, label). Each crate holds target-gated code that the
# ubuntu-latest lane never compiles.
#
# The two mobile triples are the aarch64 device ABIs the phone-resident
# runtime is built for: `aarch64-linux-android` is Android arm64 and
# `aarch64-apple-ios` is an iOS device (not the simulator). They matter for
# `mgo-phone-runtime` because its `peer_cred` module selects `SO_PEERCRED` on
# `target_os = "android"` and `getpeereid` on `target_os = "ios"`, and its
# `cfg(unix)` modules are otherwise never compiled by the Linux lane.
TARGETS: tuple[tuple[str, str, str], ...] = (
    ("x86_64-pc-windows-msvc", "mgo-backend-windows", "windows"),
    ("x86_64-apple-darwin", "mgo-backend-macos", "macos"),
    ("aarch64-apple-ios", "mgo-phone-runtime", "ios"),
    ("aarch64-linux-android", "mgo-phone-runtime", "android"),
)

# `cargo check` for a foreign target only needs the target's standard library,
# not a linker or a C toolchain. Anything beyond this is treated as absent.
INSTALL_MARKER = "lib/rustlib"


def installed_targets() -> set[str]:
    result = subprocess.run(
        ["rustup", "target", "list", "--installed"],
        capture_output=True,
        text=True,
        check=False,
    )
    if result.returncode != 0:
        return set()
    return {line.strip() for line in result.stdout.splitlines() if line.strip()}


def target_installed(target: str, rustlib: Path) -> bool:
    return (rustlib / target).is_dir()


def run_cargo(arguments: list[str]) -> subprocess.CompletedProcess[str]:
    environment = dict(os.environ)
    environment.setdefault("CARGO_BUILD_JOBS", "2")
    environment.setdefault("RUST_TEST_THREADS", "2")
    return subprocess.run(
        ["cargo", *arguments],
        cwd=str(ROOT),
        env=environment,
        capture_output=True,
        text=True,
        check=False,
    )


def error_lines(output: str) -> list[str]:
    return [
        line
        for line in (output or "").splitlines()
        if line.startswith("error") or line.startswith("error[")
    ]


def check_target(target: str, crate: str) -> tuple[bool, str]:
    """Compile and lint the crate for `target`.

    Both stages matter. `cargo check` proves the crate type-checks for the
    foreign target. `cargo clippy -- -D warnings` additionally proves it is
    lint clean there, and that is a separate property: a `cfg`-gated module
    whose code is unreachable on the foreign target leaves dead code behind,
    which `cargo check` tolerates and clippy does not. A gate that only ran
    `cargo check` would let exactly that defect through.
    """
    compiled = run_cargo(["check", "-p", crate, "--target", target])
    if compiled.returncode != 0:
        errors = error_lines(compiled.stderr)
        detail = "; ".join(errors[:6]) if errors else f"exit {compiled.returncode}"
        return False, f"does not compile: {detail}"

    linted = run_cargo(
        [
            "clippy",
            "-p",
            crate,
            "--all-targets",
            "--target",
            target,
            "--",
            "-D",
            "warnings",
        ]
    )
    if linted.returncode != 0:
        errors = error_lines(linted.stderr)
        detail = "; ".join(errors[:6]) if errors else f"exit {linted.returncode}"
        return False, f"compiles but is not lint clean: {detail}"

    return True, "compiles and is lint clean"


def main() -> None:
    if shutil.which("cargo") is None:
        print("cross-target check: FAIL: cargo is not on PATH", file=sys.stderr)
        raise SystemExit(1)

    rustlib = Path(
        subprocess.run(
            ["rustc", "--print", "sysroot"],
            capture_output=True,
            text=True,
            check=False,
        ).stdout.strip()
    ) / INSTALL_MARKER

    installed = installed_targets()
    results: list[dict[str, str]] = []
    failed = False
    skipped = False

    for target, crate, label in TARGETS:
        if target not in installed or not target_installed(target, rustlib):
            results.append(
                {
                    "target": target,
                    "crate": crate,
                    "platform": label,
                    "result": "SKIP",
                    "detail": "target toolchain not installed",
                }
            )
            skipped = True
            continue
        ok, detail = check_target(target, crate)
        results.append(
            {
                "target": target,
                "crate": crate,
                "platform": label,
                "result": "PASS" if ok else "FAIL",
                "detail": detail,
            }
        )
        if not ok:
            failed = True

    for entry in results:
        print(
            f"cross-target-result: {entry['result']} {entry['target']} "
            f"{entry['crate']} ({entry['platform']}): {entry['detail']}"
        )

    with open(
        os.environ.get("GITHUB_STEP_SUMMARY", os.devnull), "a", encoding="utf-8"
    ) as summary:
        summary.write("\n### cross-target compile check\n")
        summary.write("| target | crate | platform | result |\n")
        summary.write("| --- | --- | --- | --- |\n")
        for entry in results:
            summary.write(
                f"| `{entry['target']}` | `{entry['crate']}` | "
                f"{entry['platform']} | {entry['result']} |\n"
            )
        summary.write(
            "\nThis proves the crate compiles for that target. It is not a "
            "behaviour observation on that platform, and no capability status "
            "may be raised to `VerifiedOnNamedHost` on the strength of it.\n"
        )

    if failed:
        print(
            "cross-target check: FAIL: a target-gated crate does not compile "
            "for a target the hosted lane never builds",
            file=sys.stderr,
        )
        raise SystemExit(1)
    if skipped:
        print(
            "cross-target check: PASS with skips: some target toolchains are "
            "not installed, so those targets were not covered"
        )
        return
    print(
        "cross-target check: PASS: every target-gated crate compiles for a "
        "target the hosted lane never builds"
    )


if __name__ == "__main__":
    main()
