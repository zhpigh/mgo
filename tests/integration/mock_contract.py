#!/usr/bin/env python3
"""Phase 1 mock-only contract for the surfaces Phase 0 did not have.

The Phase 0 file of this name asserted an HTTP/browser mock contract. The
Phase 1 daemon has no HTTP surface at all: ``--http`` is rejected by the
daemon argument parser. This file replaces that contract with the Phase 1
surfaces and keeps the Phase 0 intent: the mock paths must stay mock-only,
deterministic and free of real devices, credentials and network services.

Covered here:

1. the deterministic Phase 1 conformance fixtures (pure data, no binary);
2. the daemon transport surface (no HTTP, loopback only, mock-only banner);
3. the daemon phone API bridge (``crates/mgo-daemon/src/phone_api``);
4. the shared desktop authority runtime
   (``crates/mgo-daemon/src/desktop_runtime``).

Surfaces 3 and 4 are library-only: they deliberately install no transport, so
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

import json
import re
import subprocess
from pathlib import Path

from harness import DAEMON, ROOT, require_binary, run_crate_tests

FIXTURE_DIR = ROOT / "crates/mgo-conformance/fixtures"
PHONE_API_DIR = ROOT / "crates/mgo-daemon/src/phone_api"
DESKTOP_RUNTIME_DIR = ROOT / "crates/mgo-daemon/src/desktop_runtime"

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


def check_transport_surface() -> None:
    """The Phase 1 daemon exposes the loopback/stdio transports and no HTTP."""
    require_binary(DAEMON)
    http = subprocess.run(
        [str(DAEMON), "127.0.0.1:0", "--http"],
        cwd=ROOT,
        capture_output=True,
        text=True,
        timeout=10,
    )
    require(http.returncode != 0, "the Phase 1 daemon accepted --http")
    require(
        "--http" in (http.stderr + http.stdout),
        f"the daemon did not name the refused --http option: {http.stderr!r}",
    )
    public = subprocess.run(
        [str(DAEMON), "0.0.0.0:0"],
        cwd=ROOT,
        capture_output=True,
        text=True,
        timeout=10,
    )
    require(public.returncode != 0, "the Phase 1 daemon accepted a non-loopback bind")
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

    require('PHONE_API_VERSION: &str = "1"' in mod, "the phone API version is not pinned to 1")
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
    for identifier in TRANSPORT_IDENTIFIERS:
        require(
            identifier not in combined,
            f"the phone API bridge installs a transport ({identifier}); it must stay "
            "a daemon-local library bridge",
        )
    require(
        "deny_unknown_fields" in combined,
        "the phone API wire types do not deny unknown fields",
    )
    require(
        "SessionRuntime" in mod,
        "the phone API bridge does not delegate to the authoritative SessionRuntime",
    )
    daemon_main = (ROOT / "crates/mgo-daemon/src/main.rs").read_text(encoding="utf-8")
    # The bridge may be wired into the daemon, but it must never claim a
    # production endpoint: the daemon binds exactly one listener (its own
    # loopback transport) and serves no HTTP/framework server.
    require(
        daemon_main.count("TcpListener::bind") == 1,
        "the daemon does not own exactly one loopback listener; the phone API "
        "bridge must not install a second transport",
    )
    for identifier in ("axum::", "hyper::", "warp::", "axum::serve", "Server::bind"):
        require(
            identifier not in daemon_main,
            f"the daemon transport references {identifier}; the phone API bridge "
            "must not claim a production endpoint",
        )
    return run_crate_tests("mgo-daemon", "phone_api")


def check_desktop_runtime() -> list[str]:
    """The shared desktop authority runtime is versioned and TTL-bounded."""
    require(
        DESKTOP_RUNTIME_DIR.is_dir(),
        "the shared desktop authority runtime crates/mgo-daemon/src/desktop_runtime "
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
    return run_crate_tests("mgo-daemon", "desktop_runtime")


def main():
    fixtures = check_fixtures()
    check_transport_surface()
    phone_api_tests = check_phone_api_bridge()
    desktop_tests = check_desktop_runtime()
    print(
        "mock contract: "
        f"{fixtures} deterministic fixtures, "
        "no HTTP surface and loopback-only daemon transport, "
        f"{len(phone_api_tests)} phone API bridge tests, "
        f"{len(desktop_tests)} shared desktop authority runtime tests passed"
    )


if __name__ == "__main__":
    main()
