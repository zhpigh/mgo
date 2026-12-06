#!/usr/bin/env python3
"""Prove the external SDK is usable from outside the mgo workspace.

The point of this contract is that the SDK surface is proven by a program other
than the crate that defines it. It builds and runs the committed out-of-tree
example in a temporary directory outside the repository, with a path dependency
on ``sdk/mgo-sdk``. The example uses only the SDK's re-exported surface, so a
removed or renamed public item breaks this program, not just the SDK's own unit
tests.

It also checks the package manifest's declared versioning policy and that the
example really is its own workspace and not a member of the mgo workspace.

No device, network service, credential, or account is used. The example's
transport is a deterministic in-process fake. This script runs cargo; on the
hosted lane that is expected, and it reuses the lane's build artifacts through
``CARGO_TARGET_DIR``.
"""
from __future__ import annotations

import os
import shutil
import subprocess
import sys
import tempfile
from pathlib import Path

ROOT = Path(__file__).resolve().parents[2]
SDK = ROOT / "sdk/mgo-sdk"
EXAMPLE = ROOT / "sdk/example-out-of-tree"
ROOT_MANIFEST = ROOT / "Cargo.toml"


def fail(message: str) -> None:
    print(f"sdk contract: FAIL: {message}", file=sys.stderr)
    raise SystemExit(1)


def read(path: Path) -> str:
    try:
        return path.read_text(encoding="utf-8")
    except (OSError, UnicodeDecodeError) as error:
        fail(f"cannot read {path.relative_to(ROOT)}: {error}")


def check_manifest() -> None:
    manifest = read(SDK / "Cargo.toml")
    for required in (
        'name = "mgo-sdk"',
        "[package.metadata.mgo]",
        'sdk_api_version = "1.0"',
        'versioning = "semver"',
    ):
        if required not in manifest:
            fail(f"sdk/mgo-sdk/Cargo.toml is missing: {required}")

    library = read(SDK / "src/lib.rs")
    for required in (
        "pub const SDK_API_VERSION",
        "pub const VERSIONING_POLICY",
        "pub struct MgoSdk",
        "pub enum Operation",
        "pub struct SdkError",
        "pub fn confirm_effect",
    ):
        if required not in library:
            fail(f"sdk/mgo-sdk/src/lib.rs is missing public item: {required}")

    root_manifest = read(ROOT_MANIFEST)
    if '"sdk/mgo-sdk"' not in root_manifest:
        fail("the mgo workspace does not select sdk/mgo-sdk as a member")
    if "example-out-of-tree" in root_manifest:
        fail("the out-of-tree example must not be a workspace member")


def check_example_is_out_of_tree() -> None:
    manifest = read(EXAMPLE / "Cargo.toml")
    if "[workspace]" not in manifest:
        fail("the example must declare its own empty [workspace] root")
    if 'mgo-sdk = { path = "../mgo-sdk" }' not in manifest:
        fail("the example must depend on mgo-sdk by path")
    source = read(EXAMPLE / "src/main.rs")
    for forbidden in ("mgo_harness", "mgo_core", "mgo_protocol"):
        if forbidden in source:
            fail(f"the out-of-tree example reaches past the SDK into {forbidden}")
    if "mgo_sdk" not in source:
        fail("the out-of-tree example does not use the SDK")


def build_and_run_out_of_tree() -> None:
    with tempfile.TemporaryDirectory(prefix="mgo-sdk-out-of-tree-") as temporary:
        crate = Path(temporary)
        (crate / "src").mkdir()
        (crate / "Cargo.toml").write_text(
            "\n".join(
                (
                    "[package]",
                    'name = "mgo-sdk-out-of-tree-contract"',
                    'version = "0.0.0"',
                    'edition = "2021"',
                    "publish = false",
                    "",
                    "# This package is outside the mgo workspace.",
                    "[workspace]",
                    "",
                    "[dependencies]",
                    f'mgo-sdk = {{ path = "{SDK.as_posix()}" }}',
                    "",
                )
            ),
            encoding="utf-8",
        )
        shutil.copyfile(EXAMPLE / "src/main.rs", crate / "src/main.rs")

        environment = dict(os.environ)
        environment.setdefault("CARGO_TARGET_DIR", str(ROOT / "target"))
        environment.setdefault("CARGO_BUILD_JOBS", "2")
        environment.setdefault("RUST_TEST_THREADS", "2")
        result = subprocess.run(
            [
                "cargo",
                "run",
                "--quiet",
                "--manifest-path",
                str(crate / "Cargo.toml"),
            ],
            cwd=str(crate),
            env=environment,
            capture_output=True,
            text=True,
            timeout=900,
        )
        if result.returncode != 0:
            print(result.stdout, file=sys.stderr)
            print(result.stderr, file=sys.stderr)
            fail(f"the out-of-tree SDK consumer exited {result.returncode}")
        if "SDK_CONTRACT_OK" not in result.stdout:
            print(result.stdout, file=sys.stderr)
            fail("the out-of-tree SDK consumer did not report SDK_CONTRACT_OK")


def main() -> None:
    check_manifest()
    check_example_is_out_of_tree()
    build_and_run_out_of_tree()
    print(
        "sdk contract: PASS: manifest versioning policy, SDK public items, and "
        "an out-of-tree consumer built from sdk/mgo-sdk"
    )


if __name__ == "__main__":
    main()
