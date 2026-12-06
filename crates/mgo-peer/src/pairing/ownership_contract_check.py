#!/usr/bin/env python3
"""Lightweight ownership guard for WP4b; run with python3 -I from any directory."""
from pathlib import Path
import hashlib
import re
import sys

ROOT = Path(__file__).resolve().parents[4]
OWNED = {
    "pairing": ROOT / "crates/mgo-peer/src/pairing",
    "transport": ROOT / "crates/mgo-peer/src/transport",
    "host_endpoint": ROOT / "crates/mgo-peer/src/host_endpoint",
    "mobile_client": ROOT / "crates/mgo-peer/src/mobile_client",
    "session": ROOT / "crates/mgo-peer/src/session",
}
DECLARATIONS = {
    "pairing owner": re.compile(r"\b(?:struct|enum|trait)\s+PairingAuthority\b"),
    "transport owner": re.compile(r"\b(?:trait|struct)\s+(?:PeerTransport|SecureChannel)\b"),
    "session owner": re.compile(r"\bstruct\s+RemoteSessionStore\b"),
    "host endpoint owner": re.compile(r"\bstruct\s+HostEndpoint\b"),
    "mobile client owner": re.compile(r"\bstruct\s+MobileClient\b"),
}
FORBIDDEN_OUTSIDE = {
    "crates/mgo-daemon/src": re.compile(r"\b(?:struct|enum|trait)\s+(?:PairingAuthority|RemoteSessionStore|RemoteLease|HostEndpoint|MobileClient|PeerTransport|SecureChannel)\b"),
    "crates/mgo-phone-runtime/src": re.compile(r"\b(?:struct|enum|trait)\s+(?:PairingAuthority|RemoteSessionStore|RemoteLease|HostEndpoint|MobileClient|PeerTransport|SecureChannel)\b"),
    "packaging": re.compile(r"\b(?:struct|enum|trait)\s+(?:PairingAuthority|RemoteSessionStore|RemoteLease|HostEndpoint|MobileClient|PeerTransport|SecureChannel)\b"),
}


def sha256(path: Path) -> str:
    return hashlib.sha256(path.read_bytes()).hexdigest()


def rust_files(root: Path):
    if not root.exists():
        return []
    return sorted(p for p in root.rglob("*.rs") if "target" not in p.parts)


def code_without_string_literals(source: str) -> str:
    """Ignore test-fixture strings that spell forbidden Rust declarations."""
    return re.sub(r'"(?:\\.|[^"\\])*"', '""', source)


def main() -> int:
    failures = []
    all_files = rust_files(ROOT)
    for owner, pattern in DECLARATIONS.items():
        matches = [
            p
            for p in all_files
            if pattern.search(code_without_string_literals(p.read_text(encoding="utf-8")))
        ]
        if len(matches) != 1:
            failures.append(f"{owner}: expected exactly one declaration, found {len(matches)}: {matches}")
            continue
        if not any(matches[0].is_relative_to(OWNED[name]) for name in OWNED):
            failures.append(f"{owner}: declaration outside WP4b ownership: {matches[0]}")
    for relative, pattern in FORBIDDEN_OUTSIDE.items():
        for path in rust_files(ROOT / relative):
            if pattern.search(code_without_string_literals(path.read_text(encoding="utf-8"))):
                failures.append(f"forbidden second peer state machine/transport owner: {path}")
    wp1_root = ROOT.parent / "wp1-phase1-domain-wire-impl"
    freeze_root = ROOT.parent / "wp1-final-independent-review"
    frozen_artifacts = {
        "WP1 exact file-set manifest": (
            wp1_root / "docs/reviews/wp1-final-file-set-sha256.txt",
            "3a0a0871fdeaccb96c780c75a5f943b0575af9e543016abe61580977bd848482",
        ),
        "WP1 changed-file list": (
            wp1_root / "docs/reviews/wp1-final-changed-files-sha256.txt",
            "ffaad820003615d67f6a7aa63e2c625b8e6f3df28f85284e5ffb7a65b783a12b",
        ),
        "WP1 canonical PeerBridgePort": (
            wp1_root / "crates/mgo-core/src/peer_ports.rs",
            "dcc9535cd53af293372af17d25a66e3f4c06f9e37d2e1aedf2ef09e6c27666b4",
        ),
        "WP1 downstream delta": (
            wp1_root / "docs/reviews/wp1-final-downstream-delta.md",
            "3cc765070ca3a283b72f8f8f447ddfbbbe2517cb142b778fe2ff2cfb72e04995",
        ),
        "WP1 freeze record": (
            freeze_root / "docs/reviews/wp1-contract-freeze-2026-12-06.md",
            "11d7e5cdf8c1609dac893f38b131f527df21cb4ba0fd59da70ef3fcd5e47bcb0",
        ),
    }
    canonical = wp1_root / "crates/mgo-core/src/peer_ports.rs"
    port_source = ROOT / "crates/mgo-peer/src/session/port.rs"
    if canonical.exists() and port_source.exists():
        frozen_text = canonical.read_text(encoding="utf-8")
        port_text = port_source.read_text(encoding="utf-8")
        trait = re.search(r"pub trait PeerBridgePort[^{]*\{(.*?)\n\}", frozen_text, re.S)
        implementation = re.search(r"impl PeerBridgePort for PeerBridge\s*\{(.*?)\n\}\s*#\[cfg\(test\)\]", port_text, re.S)
        if trait is None or implementation is None:
            failures.append("PeerBridgePort: frozen trait or WP4b implementation was not found")
        else:
            expected_methods = set(re.findall(r"\n    fn (\w+)\(", trait.group(1)))
            actual_methods = set(re.findall(r"\n    fn (\w+)\(", implementation.group(1)))
            if len(expected_methods) != 21 or actual_methods != expected_methods:
                failures.append(f"PeerBridgePort: expected 21 frozen methods {sorted(expected_methods)}, got {sorted(actual_methods)}")
            else:
                print("PASS: WP4b PeerBridgePort implements all 21 frozen methods")
        required_calls = [
            "validate_peer_request(",
            ".validate_for_operation(",
            "stage_authenticated_manifest(",
            "authorize_activation(",
            "commit_activation(",
            "resolve_activation_commit(",
            "mark_destination_ready(",
            "abort_transfer(",
            "renew_frozen_remote_lease(",
        ]
        for call in required_calls:
            if call not in port_text:
                failures.append(f"PeerBridgePort: missing frozen semantic call site {call}")
        if "f28bb13c4048324eb23db187a9c9e8a2b2c9ef400f66c9224875583aa1d049b0" in port_text:
            failures.append("PeerBridgePort: obsolete WP1 seam hash remains")
    for label, (path, expected) in frozen_artifacts.items():
        if not path.exists():
            failures.append(f"{label} is missing: {path}")
            continue
        digest = sha256(path)
        if digest != expected:
            failures.append(f"{label} hash mismatch: expected {expected}, got {digest}")
        else:
            print(f"{label} SHA-256: {digest}")
    for name, directory in OWNED.items():
        files = rust_files(directory)
        if not files:
            failures.append(f"owned module {name} has no Rust source")
        print(f"{name}: {len(files)} Rust source file(s)")
    if failures:
        for failure in failures:
            print(f"FAIL: {failure}", file=sys.stderr)
        return 1
    print("PASS: exactly one WP4b owner for pairing, transport, session, host endpoint and mobile client")
    print("PASS: no second peer state machine/transport owner in WP3, WP4 or packaging paths")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
