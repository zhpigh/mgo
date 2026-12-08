#!/usr/bin/env python3
"""Phase 1 mock-only contract for the surfaces this tree exposes.

The Phase 0 file of this name asserted the browser-console HTTP mock contract.
Phase 1 keeps that human observation/input surface: the daemon accepts
``--http <loopback-addr>`` and serves ``apps/mgo-desktop/index.html`` plus the
loopback status/RPC endpoints, alongside the loopback JSON-lines and stdio
transports. This file asserts that surface directly and keeps the Phase 0
intent: the mock paths must stay mock-only, deterministic and free of real
devices, credentials and network services.

Covered here:

1. the deterministic Phase 1 conformance fixtures (pure data, no binary);
2. the daemon transport surface (loopback JSON-lines, stdio and the browser
   console; loopback-only and mock-only, with non-loopback binds refused);
3. the daemon backend selection (``--backend mock|android``): the default is
   the unchanged mock, the android mode is a real-device backend with no
   device attached (or with an unauthorized device), an unknown name is
   refused before binding, and neither android nor an unknown name can
   silently yield a working mock;
4. the daemon phone API bridge (``crates/mgo-daemon/src/phone_api``), which
   installs no transport of its own;
5. the shared desktop authority runtime
   (``crates/mgo-desktop-runtime/src/desktop_runtime``).

Surfaces 4 and 5 are library-only: they deliberately install no transport, so
there is no endpoint to call. They are exercised in two ways:

* statically, by pinning the frozen source contract of the bridge and of the
  desktop runtime; and
* behaviourally, by running the unit-test binaries that the heavy gate
  (``just test`` -> ``cargo test --workspace``) already built for the
  ``mgo-daemon`` crate.

No cargo invocation, no network service, no device, no credential.

Requires the heavy-gate build output; run ``just build-daemon`` and
``just test`` first.
"""
from __future__ import annotations

import contextlib
import http.client
import json
import os
import re
import socket
import subprocess
import tempfile
from pathlib import Path

from harness import (
    DAEMON,
    ROOT,
    Daemon,
    acquire,
    execute,
    fake_real_transport_env,
    free_port,
    require_binary,
    run_crate_tests,
    wait_tcp,
)

FIXTURE_DIR = ROOT / "crates/mgo-conformance/fixtures"
PHONE_API_DIR = ROOT / "crates/mgo-daemon/src/phone_api"
DESKTOP_RUNTIME_DIR = ROOT / "crates/mgo-desktop-runtime/src/desktop_runtime"

FIXTURE_SETS = (
    "connected-phone.json",
    "desktop-local.json",
    "paired-computer-daemon.json",
    "phone-local.json",
)

REQUIRED_FIXTURE_FIELDS = (
    "actor_id",
    "authority_kind",
    "authority_scope",
    "desktop_authority",
    "direction",
    "fixture_id",
    "ledger_namespace",
    "mode",
    "queue_namespace",
    "session_id",
    "surface_id",
    "target_id",
    "target_kind",
    "target_lineage_id",
)

# A desktop-scoped target has no device: the shared desktop authority owns a
# desktop installation, not a phone.
DEVICE_SCOPED_DIRECTIONS = {"connected_phone"}
DESKTOP_SCOPED_DIRECTIONS = {"local_desktop", "connected_computer", "local_phone"}

CREDENTIAL_KEY = re.compile(
    r"(password|passwd|secret|api[_-]?key|access[_-]?key|token|credential)",
    re.IGNORECASE,
)

# Fields the phone API bridge and the desktop runtime must never own
# themselves: the bridge delegates every mutation to the one authoritative
# runtime instead of keeping a second copy of the state.
FORBIDDEN_STATE_FIELDS = {
    "claim",
    "claims",
    "session",
    "sessions",
    "lease",
    "leases",
    "fence",
    "fences",
    "journal",
    "audit",
    "ledger",
    "store",
    "idempotency",
    "grant",
    "grants",
    "token",
    "tokens",
    "credential",
    "credentials",
}

TRANSPORT_IDENTIFIERS = (
    "TcpListener",
    "TcpStream",
    "UnixListener",
    "UnixStream",
    "std::net",
    "tokio::net",
    "axum::",
    "hyper::",
    "warp::",
)


def require(condition: bool, message: str) -> None:
    if not condition:
        raise AssertionError(message)


def read(path: Path) -> str:
    require(path.exists(), f"required Phase 1 source is missing: {path}")
    return path.read_text(encoding="utf-8")


def struct_fields(text: str, struct_name: str) -> list[str]:
    """Field names declared by a Rust struct, without the body noise."""
    marker = f"struct {struct_name}"
    index = text.find(marker)
    require(index >= 0, f"struct {struct_name} not found")
    start = text.find("{", index)
    require(start >= 0, f"struct {struct_name} has no body")
    end = text.find("}", start)
    require(end >= 0, f"struct {struct_name} body is not closed")
    body = text[start + 1 : end]
    fields = []
    for line in body.splitlines():
        stripped = line.strip()
        if not stripped or stripped.startswith("//") or ":" not in stripped:
            continue
        name = stripped.split(":", 1)[0].strip()
        if name and re.fullmatch(r"[A-Za-z_][A-Za-z0-9_]*", name):
            fields.append(name)
    return fields


def check_fixtures() -> int:
    """The Phase 1 conformance fixtures are deterministic, mock-only data."""
    total = 0
    for name in FIXTURE_SETS:
        path = FIXTURE_DIR / name
        require(path.exists(), f"missing conformance fixture: {path}")
        payload = json.loads(path.read_text(encoding="utf-8"))
        require(
            payload.get("schema") == "mgo.conformance.fixture-set.v1",
            f"{name}: unexpected fixture schema: {payload.get('schema')!r}",
        )
        require(payload.get("mock") is True, f"{name}: fixture set is not marked mock")
        fixtures = payload.get("fixtures")
        require(isinstance(fixtures, list) and fixtures, f"{name}: fixture set is empty")
        for fixture in fixtures:
            total += 1
            for field in REQUIRED_FIXTURE_FIELDS:
                require(field in fixture, f"{name}: fixture is missing {field!r}")
            direction = fixture["direction"]
            require(
                direction in DEVICE_SCOPED_DIRECTIONS | DESKTOP_SCOPED_DIRECTIONS,
                f"{name}: unknown fixture direction {direction!r}",
            )
            device_id = fixture.get("device_id", "missing")
            if direction in DEVICE_SCOPED_DIRECTIONS:
                require(
                    isinstance(device_id, str) and device_id.startswith("device:"),
                    f"{name}: phone-scoped fixture has no device scope: {device_id!r}",
                )
            else:
                require(
                    device_id is None,
                    f"{name}: desktop-scoped fixture must not claim a device: {device_id!r}",
                )
            for key, value in fixture.items():
                require(
                    not CREDENTIAL_KEY.search(key),
                    f"{name}: fixture carries a credential-shaped field {key!r}",
                )
                require(
                    not (isinstance(value, str) and CREDENTIAL_KEY.search(value)),
                    f"{name}: fixture value for {key!r} looks like a credential",
                )
    return total


def raw_http(port: int, method: str, path: str, *, body=None, headers=None):
    """One request to the loopback console; returns ``(status, body bytes)``."""
    connection = http.client.HTTPConnection("127.0.0.1", port, timeout=4)
    try:
        connection.request(method, path, body=body, headers=headers or {})
        response = connection.getresponse()
        return response.status, response.read()
    finally:
        connection.close()


@contextlib.contextmanager
def fake_adb_env(devices_output: str):
    """A deterministic fake ``adb``; never installs or drives a real one.

    The daemon is pointed at it with ``--adb-path`` (and it is also first on
    ``PATH``). The marker records that the daemon's read-only startup
    enumeration ran. No device, no real adb process, no credential.
    """
    with tempfile.TemporaryDirectory(prefix="mgo-fake-adb-") as tmp:
        root = Path(tmp)
        output_file = root / "devices.txt"
        output_file.write_text(devices_output, encoding="utf-8")
        marker = root / "adb-invoked"
        script = root / "adb"
        script.write_text(
            "#!/bin/sh\n"
            f"printf 'invoked\\n' >> '{marker}'\n"
            f"cat '{output_file}'\n",
            encoding="utf-8",
        )
        script.chmod(0o755)
        env = os.environ.copy()
        # Never let an inherited override leak a real adb into this contract.
        env.pop("MGO_ADB_PATH", None)
        env["PATH"] = str(root) + os.pathsep + env.get("PATH", "")
        env["PYTHONDONTWRITEBYTECODE"] = "1"
        yield env, marker, script


def backend_status(daemon: Daemon) -> dict:
    response = daemon.rpc({"op": "get_backend", "device_id": "local"})
    require(response.get("ok") is True, f"get_backend failed: {response}")
    return response["data"]["backend"]


def backend_capabilities(daemon: Daemon) -> list:
    response = daemon.rpc({"op": "get_status", "device_id": "local"})
    require(response.get("ok") is True, f"get_status failed: {response}")
    return response["data"]["capabilities"]


def refused_lease(daemon: Daemon) -> dict:
    return daemon.rpc(
        {
            "op": "acquire_lease",
            "device_id": "local",
            "ttl_ms": 1_000,
            "actor_id": "backend-contract",
        }
    )


def check_backend_selection() -> None:
    """The daemon selects mock by default and can select the real ADB backend.

    Direct assertions, not counts: the default mock keeps its status and
    counters; ``--backend android`` is a non-mock real-device backend that is
    offline with no authorized device; an unauthorized attached device stays
    offline and pairing-required; and an unknown backend name is refused
    before any listener is created, so neither path can silently become a
    working mock.
    """
    # 1. Default is the mock, with unchanged status and counters.
    with fake_real_transport_env() as (env, marker):
        with Daemon(env=env) as daemon:
            backend = backend_status(daemon)
            require(backend["mock"] is True, backend)
            require(backend["transport"] == "mock-contract", backend)
            require(backend["real_device"] is False, backend)
            require(backend["real_transport_calls"] == 0, backend)
            require(
                "mock_observation" in backend_capabilities(daemon),
                "the default backend lost its mock observation capability",
            )
            lease = acquire(daemon, actor="backend-default")
            executed = execute(
                daemon, lease, {"action": "tap", "params": {"x": 1, "y": 2}}
            )
            require(executed.get("ok") is True, executed)
            after = backend_status(daemon)
            require(after["mock"] is True, after)
            require(after["action_calls"] == 1, after)
            require(after["action_attempts"] == 1, after)
            require(
                after["input_reached_device"] is False,
                "a mock action must never claim input reached a device",
            )
            require(after["real_transport_calls"] == 0, after)
        require(not marker.exists(), "the default mock backend invoked adb/scrcpy")

    # 2. android, adb available, no device attached: real backend, no device.
    with fake_adb_env("List of devices attached\n") as (env, marker, script):
        daemon = Daemon(
            extra_args=("--backend", "android", "--adb-path", str(script)), env=env
        )
        try:
            backend = backend_status(daemon)
            require(backend["mock"] is False, "android was presented as the mock")
            require(backend["real_device"] is False, backend)
            require(backend["online"] is False, backend)
            require(backend["transport"] == "adb", backend)
            require(backend["name"] == "android-adb", backend)
            require(
                backend["real_transport_calls"] == 1,
                f"one startup enumeration must be one honest transport call: {backend}",
            )
            capabilities = backend_capabilities(daemon)
            require("touch" in capabilities, capabilities)
            require(
                "mock_observation" not in capabilities,
                "the android backend advertised the mock observation capability",
            )
            refused = refused_lease(daemon)
            require(refused.get("ok") is False, refused)
            require(
                refused["data"]["error"]["code"] == "backend_disconnected",
                refused,
            )
            require(marker.exists(), "the android startup probe did not run adb")
        finally:
            stderr = daemon.stop()
        require("no device attached" in stderr, stderr)
        require("not falling back" in stderr, stderr)

    # 3. android, adb override missing: explicit adb-unavailable, no fallback.
    with fake_real_transport_env() as (env, marker):
        daemon = Daemon(
            extra_args=("--backend", "android", "--adb-path", "/nonexistent/mgo-adb"),
            env=env,
        )
        try:
            backend = backend_status(daemon)
            require(backend["mock"] is False, backend)
            require(backend["online"] is False, backend)
            refused = refused_lease(daemon)
            require(
                refused.get("ok") is False
                and refused["data"]["error"]["code"] == "backend_disconnected",
                refused,
            )
        finally:
            stderr = daemon.stop()
        require("adb-unavailable" in stderr, stderr)
        require(
            not marker.exists(),
            "a missing --adb-path silently fell through to another adb",
        )

    # 4. android, a present but unauthorized device: pairing required, offline.
    unauthorized = (
        "List of devices attached\n"
        "SYNTHETICDEVICE01     unauthorized usb:1-1 transport_id:1\n"
    )
    with fake_adb_env(unauthorized) as (env, marker, script):
        daemon = Daemon(
            extra_args=("--backend", "android", "--adb-path", str(script)), env=env
        )
        try:
            backend = backend_status(daemon)
            require(backend["mock"] is False, backend)
            require(backend["real_device"] is False, backend)
            require(backend["online"] is False, backend)
            refused = refused_lease(daemon)
            require(
                refused.get("ok") is False
                and refused["data"]["error"]["code"] == "backend_disconnected",
                refused,
            )
        finally:
            stderr = daemon.stop()
        require("pairing-required=1" in stderr, stderr)
        require("approve the USB debugging prompt" in stderr, stderr)

    # 5. Unknown names are refused before binding and never become the mock.
    port = free_port()
    refused_start = subprocess.run(
        [str(DAEMON), f"127.0.0.1:{port}", "--backend", "adb"],
        cwd=ROOT,
        capture_output=True,
        text=True,
        timeout=10,
    )
    require(refused_start.returncode != 0, "the daemon accepted an unknown backend")
    output = refused_start.stderr + refused_start.stdout
    require("unsupported backend" in output, output)
    require("mock" in output and "android" in output, output)
    require(
        "mock-only" not in output,
        "an unknown backend unexpectedly started the mock backend",
    )
    with contextlib.suppress(OSError):
        with socket.create_connection(("127.0.0.1", port), timeout=0.2):
            raise AssertionError("an unknown backend left a daemon listening")

    missing_value = subprocess.run(
        [str(DAEMON), "--backend"],
        cwd=ROOT,
        capture_output=True,
        text=True,
        timeout=10,
    )
    require(
        missing_value.returncode != 0,
        "--backend without a value was accepted",
    )
    require(
        "mock, android" in (missing_value.stderr + missing_value.stdout),
        missing_value.stderr,
    )


def check_transport_surface() -> None:
    """The daemon serves loopback JSON-lines, stdio and the browser console.

    ``--http <loopback-addr>`` is accepted and serves the exact
    ``apps/mgo-desktop/index.html`` bytes plus JSON status/RPC while the
    JSON-lines transport keeps running. Every bind is loopback-only: a
    non-loopback ``--http`` bind and a non-loopback JSON-transport bind are
    refused, and ``--stdio`` cannot be combined with ``--http``.
    """
    require_binary(DAEMON)
    index_html = (ROOT / "apps/mgo-desktop/index.html").read_bytes()
    http_port = free_port()

    with Daemon(extra_args=("--http", f"127.0.0.1:{http_port}")) as daemon:
        wait_tcp(http_port, daemon.proc)

        status, body = raw_http(http_port, "GET", "/")
        require(status == 200, f"the console / returned HTTP {status}")
        require(
            body == index_html,
            "the console did not return the exact apps/mgo-desktop/index.html bytes",
        )

        status, body = raw_http(http_port, "GET", "/api/status")
        require(status == 200, f"the console /api/status returned HTTP {status}")
        status_payload = json.loads(body)
        require(
            status_payload.get("ok") is True,
            f"the console /api/status was not ok: {status_payload}",
        )

        status, body = raw_http(
            http_port,
            "POST",
            "/api/rpc",
            body=json.dumps({"op": "get_status", "device_id": "local"}).encode(),
            headers={"Content-Type": "application/json"},
        )
        require(status == 200, f"the console /api/rpc returned HTTP {status}")
        rpc_payload = json.loads(body)
        require(
            rpc_payload.get("ok") is True,
            f"the console /api/rpc was not ok: {rpc_payload}",
        )

        require(
            daemon.rpc({"op": "get_status", "device_id": "local"}).get("ok") is True,
            "the JSON-lines transport stopped serving when --http was enabled",
        )

    refused_http = subprocess.run(
        [str(DAEMON), "--http", "0.0.0.0:0"],
        cwd=ROOT,
        capture_output=True,
        text=True,
        timeout=10,
    )
    require(
        refused_http.returncode != 0,
        "the daemon accepted a non-loopback --http bind",
    )
    require(
        "loopback" in (refused_http.stderr + refused_http.stdout),
        f"the daemon did not explain the --http loopback restriction: {refused_http.stderr!r}",
    )

    missing_address = subprocess.run(
        [str(DAEMON), "--http"],
        cwd=ROOT,
        capture_output=True,
        text=True,
        timeout=10,
    )
    require(
        missing_address.returncode != 0,
        "the daemon accepted --http without an address",
    )
    require(
        "--http" in (missing_address.stderr + missing_address.stdout),
        f"the daemon did not name the refused --http option: {missing_address.stderr!r}",
    )

    combined = subprocess.run(
        [str(DAEMON), "--stdio", "--http", "127.0.0.1:0"],
        cwd=ROOT,
        capture_output=True,
        text=True,
        timeout=10,
    )
    require(
        combined.returncode != 0,
        "the daemon accepted --stdio combined with --http",
    )
    require(
        "cannot be combined" in (combined.stderr + combined.stdout),
        f"the daemon did not explain the --stdio/--http exclusion: {combined.stderr!r}",
    )

    public = subprocess.run(
        [str(DAEMON), "0.0.0.0:0"],
        cwd=ROOT,
        capture_output=True,
        text=True,
        timeout=10,
    )
    require(
        public.returncode != 0,
        "the daemon accepted a non-loopback JSON-transport bind",
    )
    require(
        "loopback" in (public.stderr + public.stdout),
        f"the daemon did not explain the loopback restriction: {public.stderr!r}",
    )


def check_phone_api_bridge() -> list[str]:
    """The daemon phone API bridge is versioned, bounded and transport-free."""
    require(
        PHONE_API_DIR.is_dir(),
        "the daemon phone API bridge module crates/mgo-daemon/src/phone_api is "
        "absent from this tree; the Phase 1 gate requires it",
    )
    mod = read(PHONE_API_DIR / "mod.rs")
    dto = read(PHONE_API_DIR / "dto.rs")
    combined = mod + dto

    require('PHONE_API_VERSION_1: &str = "1"' in mod and 'PHONE_API_VERSION_2: &str = "2"' in mod, "the phone API compatibility versions are not pinned")
    require(
        "MAX_PHONE_API_REQUEST_BYTES: usize = 65_536" in mod,
        "the phone API request size limit is not pinned to 64 KiB",
    )
    require(
        "MAX_PHONE_API_TIMEOUT_MS: u64 = 10_000" in mod,
        "the phone API timeout ceiling is not pinned to 10 seconds",
    )
    require("PhoneApiDispatcher" in mod, "the phone API dispatcher is missing")
    fields = struct_fields(mod, "PhoneApiDispatcher")
    require(fields, "the phone API dispatcher declares no field")
    for field in fields:
        require(
            field not in FORBIDDEN_STATE_FIELDS,
            f"the phone API bridge owns {field!r} itself; it must delegate to the "
            "one authoritative runtime",
        )
    # The bridge installs no transport of its own. Scan the whole module, not
    # just the two files read above, so a new file cannot smuggle in a socket.
    # This is the invariant the retired "exactly one listener counted in
    # main.rs" check was protecting; it survives the console's return.
    phone_api_sources = sorted(PHONE_API_DIR.rglob("*.rs"))
    require(phone_api_sources, "the phone API bridge has no Rust source")
    for path in phone_api_sources:
        source = path.read_text(encoding="utf-8")
        relative = path.relative_to(ROOT)
        for identifier in TRANSPORT_IDENTIFIERS:
            require(
                identifier not in source,
                f"the phone API bridge installs a transport ({identifier}) in "
                f"{relative}; it must stay a daemon-local library bridge",
            )
        require(
            "bind(" not in source,
            f"the phone API bridge binds a socket in {relative}; it must install "
            "no transport of its own",
        )
    require(
        "deny_unknown_fields" in combined,
        "the phone API wire types do not deny unknown fields",
    )
    require(
        "SessionRuntime" in mod,
        "the phone API bridge does not delegate to the authoritative SessionRuntime",
    )
    # The console is a bounded loopback server of the daemon's own; neither it
    # nor the bridge may pull in a production HTTP framework.
    daemon_main = (ROOT / "crates/mgo-daemon/src/main.rs").read_text(encoding="utf-8")
    for identifier in ("axum::", "hyper::", "warp::", "axum::serve", "Server::bind"):
        require(
            identifier not in daemon_main,
            f"the daemon transport references {identifier}; the console and the "
            "phone API bridge must not claim a production framework endpoint",
        )
    return run_crate_tests("mgo-daemon", "phone_api")


def check_desktop_runtime() -> list[str]:
    """The shared desktop authority runtime is versioned and TTL-bounded."""
    require(
        DESKTOP_RUNTIME_DIR.is_dir(),
        "the shared desktop authority runtime crates/mgo-desktop-runtime/src/desktop_runtime "
        "is absent from this tree",
    )
    model = read(DESKTOP_RUNTIME_DIR / "model.rs")
    require(
        "DESKTOP_AUTHORITY_SNAPSHOT_VERSION: u32 = 1" in model,
        "the desktop authority snapshot version is not pinned to 1",
    )
    require(
        "MAX_CLAIM_TTL_MS: u64 = 60_000" in model,
        "the desktop claim TTL ceiling is not pinned to 60 seconds",
    )
    require(
        "MAX_TARGET_LEASE_TTL_MS: u64 = 300_000" in model,
        "the desktop target lease TTL ceiling is not pinned to 300 seconds",
    )
    require(
        (DESKTOP_RUNTIME_DIR / "mock_store.rs").exists(),
        "the desktop authority mock store is missing; the runtime must stay mock-testable",
    )
    return run_crate_tests("mgo-desktop-runtime", "desktop_runtime")


def main():
    fixtures = check_fixtures()
    check_backend_selection()
    check_transport_surface()
    phone_api_tests = check_phone_api_bridge()
    desktop_tests = check_desktop_runtime()
    print(
        "mock contract: "
        f"{fixtures} deterministic fixtures, "
        "mock-default and explicit android backend selection (android refused "
        "for unknown names, offline without an authorized device), "
        "loopback JSON-lines, stdio and browser-console transports, "
        "a transport-free phone API bridge, "
        f"{len(phone_api_tests)} phone API bridge tests, "
        f"{len(desktop_tests)} shared desktop authority runtime tests passed"
    )


if __name__ == "__main__":
    main()
