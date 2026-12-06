#!/usr/bin/env python3
"""Loopback-only helpers for deterministic mock contract tests.

Ported from the Phase 0 gate (commit 14e8aa515576ec56b869f790c0e5b23d538f0f1f)
and adapted to the Phase 1 integration tree.

Phase 1 differences from the Phase 0 harness:

* The HTTP surface was removed. The Phase 1 daemon rejects ``--http``; the
  Phase 1 contract is the loopback TCP transport and the stdio transport only.
  ``mock_contract.py`` asserts that ``--http`` is refused.
* Helpers were added for the Phase 1 library-only surfaces (the daemon phone
  API bridge and the shared desktop authority runtime). Those surfaces have no
  installed transport, so their behaviour is exercised through the unit-test
  binaries that the heavy gate already built, never through a new endpoint.

Every helper here is mock-only: loopback sockets, the mock Android backend and
deterministic fixtures. No real device, network service, credential or
account is ever used.
"""
from __future__ import annotations

import contextlib
import json
import os
import socket
import subprocess
import tempfile
import time
from pathlib import Path

ROOT = Path(__file__).resolve().parents[2]
DAEMON = ROOT / "target/debug/mgo-daemon"
CLI = ROOT / "target/debug/mgo-cli"
MCP = ROOT / "target/debug/mgo-mcp"
DEPS = ROOT / "target/debug/deps"


def require_binary(path: Path) -> Path:
    """Fail with an actionable message when a heavy-gate binary is missing."""
    if not path.exists():
        raise SystemExit(
            f"missing build output {path}; run the heavy gate stage "
            "`just build-daemon` (cargo build -p mgo-daemon -p mgo-cli -p mgo-mcp) first"
        )
    return path


def free_port() -> int:
    with socket.socket() as sock:
        sock.bind(("127.0.0.1", 0))
        return sock.getsockname()[1]


def wait_tcp(port: int, proc: subprocess.Popen, timeout: float = 5.0) -> None:
    deadline = time.monotonic() + timeout
    while time.monotonic() < deadline:
        if proc.poll() is not None:
            stderr = proc.stderr.read().decode() if proc.stderr else ""
            raise RuntimeError(f"daemon exited {proc.returncode}: {stderr}")
        try:
            with socket.create_connection(("127.0.0.1", port), timeout=0.2):
                return
        except OSError:
            time.sleep(0.01)
    raise TimeoutError(f"daemon did not listen on {port}")


def rpc(port: int, request: dict, timeout: float = 4.0) -> dict:
    with socket.create_connection(("127.0.0.1", port), timeout=timeout) as sock:
        sock.settimeout(timeout)
        sock.sendall((json.dumps(request) + "\n").encode())
        with sock.makefile("rb") as stream:
            line = stream.readline()
    if not line:
        raise RuntimeError("daemon closed without a response")
    return json.loads(line)


class Daemon:
    """A mock-only daemon bound to a free loopback port."""

    def __init__(self, *, extra_args=(), env=None):
        require_binary(DAEMON)
        self.port = free_port()
        args = [str(DAEMON), f"127.0.0.1:{self.port}", *extra_args]
        self.proc = subprocess.Popen(
            args,
            cwd=ROOT,
            env=env,
            stdout=subprocess.DEVNULL,
            stderr=subprocess.PIPE,
        )
        wait_tcp(self.port, self.proc)

    def rpc(self, request: dict, timeout: float = 4.0) -> dict:
        return rpc(self.port, request, timeout)

    def stop(self) -> str:
        if self.proc.poll() is None:
            self.proc.terminate()
        try:
            _, stderr = self.proc.communicate(timeout=3)
        except subprocess.TimeoutExpired:
            self.proc.kill()
            _, stderr = self.proc.communicate(timeout=3)
        return stderr.decode()

    def __enter__(self):
        return self

    def __exit__(self, exc_type, exc, tb):
        self.stop()


@contextlib.contextmanager
def fake_real_transport_env():
    """Put marker-writing adb/scrcpy shims first; mock mode must never invoke them."""
    with tempfile.TemporaryDirectory(prefix="mgo-contract-") as tmp:
        root = Path(tmp)
        marker = root / "real-transport-invoked"
        for name in ("adb", "scrcpy"):
            script = root / name
            script.write_text(
                "#!/bin/sh\n"
                "printf 'invoked\\n' >> \"$MGO_REAL_TRANSPORT_MARKER\"\n"
                "exit 99\n"
            )
            script.chmod(0o755)
        env = os.environ.copy()
        env["PATH"] = str(root) + os.pathsep + env.get("PATH", "")
        env["MGO_REAL_TRANSPORT_MARKER"] = str(marker)
        env["PYTHONDONTWRITEBYTECODE"] = "1"
        yield env, marker


def acquire(daemon: Daemon, ttl_ms: int = 30_000, actor: str = "contract-test") -> dict:
    response = daemon.rpc(
        {
            "op": "acquire_lease",
            "device_id": "local",
            "ttl_ms": ttl_ms,
            "actor_id": actor,
        }
    )
    assert response["ok"], response
    return response["data"]


def execute(daemon: Daemon, lease: dict, action: dict, timeout_ms: int = 1000) -> dict:
    return daemon.rpc(
        {
            "op": "execute",
            "device_id": "local",
            "lease_id": lease["lease_id"],
            "fence": lease["fence"],
            "session_id": lease["session_id"],
            "action": action,
            "timeout_ms": timeout_ms,
        }
    )


def error_code(response: dict) -> str:
    assert not response["ok"], response
    return response["data"]["error"]["code"]


def _candidate_roots() -> list[Path]:
    """Every directory cargo may have written test binaries into.

    Cargo layouts differ by version: older cargo writes unit-test binaries to
    ``target/debug/deps`` while cargo 1.100.1 writes them to
    ``target/debug/build/<crate>/<hash>/out``. Scan both so the harness works
    on whichever cargo is in use; scanning directories is still cargo-free.
    """
    roots: list[Path] = []
    if DEPS.is_dir():
        roots.append(DEPS)
    build = ROOT / "target/debug/build"
    if build.is_dir():
        roots.extend(path for path in build.glob("*/*/out") if path.is_dir())
    return roots


def crate_test_binaries(crate: str) -> list[Path]:
    """Already-built cargo test binaries for a workspace crate.

    The heavy gate builds them under ``target/debug/deps`` on older cargo and
    under ``target/debug/build/*/*/out`` on cargo 1.100.1. This helper never
    invokes cargo; it only reuses binaries that the heavy gate already built.
    """
    prefix = crate.replace("-", "_") + "-"
    found: dict[str, Path] = {}
    for root in _candidate_roots():
        for candidate in root.glob(f"{prefix}*"):
            if candidate.suffix == ".d" or candidate.is_dir():
                continue
            if not os.access(candidate, os.X_OK):
                continue
            # The same artifact can exist in both layouts on an incremental
            # tree; keep the newest copy of each name so a stale binary is not
            # executed twice.
            current = found.get(candidate.name)
            if current is None or candidate.stat().st_mtime > current.stat().st_mtime:
                found[candidate.name] = candidate
    return sorted(found.values(), key=lambda path: path.stat().st_mtime, reverse=True)


def list_tests(binary: Path) -> list[str] | None:
    """Names of the tests in an already-built test binary.

    Returns ``None`` when the binary is not a test harness: the cargo build
    layouts also hold artifacts that are not runnable test binaries. A test
    binary whose listing fails is reported, not silently skipped.
    """
    result = subprocess.run(
        [str(binary), "--list"],
        cwd=ROOT,
        capture_output=True,
        text=True,
        timeout=120,
    )
    if result.returncode != 0:
        # Non-test binaries in the cargo layouts refuse `--list` with their own
        # argument-parser wording. The daemon binary (`cargo build` writes it
        # into target/debug/deps as well) says "unknown option: --list"; a
        # libtest harness never does. Recognizing these does not skip any test:
        # a test binary whose listing fails for any other reason still raises.
        if (
            "Unrecognized option" in result.stderr
            or "unexpected argument" in result.stderr
            or "unknown option: --list" in result.stderr
        ):
            return None
        raise RuntimeError(f"{binary} --list failed: {result.stderr}")
    names = []
    for line in result.stdout.splitlines():
        if ": test" in line:
            names.append(line.split(": test", 1)[0].strip())
    return names


def run_crate_tests(crate: str, name_filter: str) -> list[str]:
    """Run the already-built unit tests of one crate that match a name filter.

    Returns the names of the tests that were selected. Raises when no test
    matches: a filter that selects nothing would silently pass, and a missing
    Phase 1 surface must be reported, not ignored.
    """
    selected: list[str] = []
    for binary in crate_test_binaries(crate):
        names = list_tests(binary)
        if names is None:
            continue
        matched = [name for name in names if name_filter in name]
        if not matched:
            continue
        result = subprocess.run(
            [str(binary), name_filter, "--test-threads=2"],
            cwd=ROOT,
            capture_output=True,
            text=True,
            timeout=1800,
        )
        if result.returncode != 0:
            raise AssertionError(
                f"{crate} tests matching {name_filter!r} failed in {binary}:\n"
                f"{result.stdout[-4000:]}\n{result.stderr[-4000:]}"
            )
        selected.extend(matched)
    if not selected:
        raise AssertionError(
            f"no already-built {crate} test matched {name_filter!r}; "
            "run the heavy gate stage `just test` (cargo test --workspace) first, "
            "and confirm the Phase 1 surface is present in this tree"
        )
    return sorted(set(selected))
