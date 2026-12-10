# Changelog

All notable changes to `mgo` are documented in this file.

The format follows [Keep a Changelog](https://keepachangelog.com/en/1.1.0/), and `mgo` adheres to [Semantic Versioning](https://semver.org/spec/v2.0.0.html).

---

## [Unreleased]

### Added
- **Automated Zero-GPL License Gate (`scripts/check-licenses.py`)**: Zero-dependency Python 3 SPDX expression parser and Cargo lockfile auditor (`--self-test`, `--json`) enforcing permissive-only dependencies (understanding `OR`, `AND`, `WITH`, legacy `/`, and parentheses) across all 3 OSes in `.github/workflows/ci.yml`.
- **CI Script & Doctor Smoke Enforcement**: Permanently wired `scripts/check-licenses.py`, `py_compile` across `examples/scripts/*.py`, `mgo doctor --json`, and `examples/scripts/multi-phone-mcp-demo.py --mock` into all 3 required GitHub Actions CI jobs.
- **Open-Source Governance Documentation**: Added root [`LICENSE`](LICENSE) (Apache-2.0), [`SECURITY.md`](SECURITY.md), [`CONTRIBUTING.md`](CONTRIBUTING.md), and [`CHANGELOG.md`](CHANGELOG.md).

### Fixed
- **HarmonyOS 2in1 Pairing Modal Key Isolation**: Prevented `handleKeyEvent` in `mobile/harmonyos/entry/src/main/ets/pages/Index.ets` from forwarding keystrokes or shortcuts to the mirrored device while the pairing modal (`pairingPeerUrl`) is open.
- **MCP Demo Subprocess Cleanup**: Ensured `McpClient.__enter__` in `examples/scripts/multi-phone-mcp-demo.py` cleanly terminates and reaps the spawned `mgo mcp` child process if JSON-RPC initialization fails before `__exit__` runs.

---

## [2.0.0-alpha.1] — Snapshot at `master` (`794eac6`, PR #31–#51)

### Architecture & Platform Foundation
- **Unified 6-Crate Rust Workspace** (`mgo-core`, `mgo-backends`, `mgo-daemon`, `mgo-cli`, `mgo-desktop`, `mgo-mobile-ffi`) covering **7 operating systems** (`macOS`, `Windows`, `Linux`, `HarmonyOS Desktop`, `iOS`, `Android`, `HarmonyOS Mobile`) and **4 unified control directions** (A: Desktop → Self, B: Desktop → Attached Phone, C: Mobile → Self, D: Bidirectional Cross-Device Peer Mesh) across **56 directed links** (`#31`, `#36`, `#37`, `#40`, `#41`, `#44`).
- **4 First-Class AI Harness Surfaces**:
  - 12-tool stdio JSON-RPC 2.0 MCP Server (`mgo mcp`)
  - Agent Skill (`skills/mgo-control/SKILL.md`) synced with `mgo doctor` and safety invariants (`#31`, `#49`)
  - Scriptable `--json` CLI (`mgo`) with cross-platform `mgo doctor --json/--strict` and `mgo verify --mock --json` (`#31`, `#49`)
  - Loopback REST v2 (`/api/v2/*`), live mirror WebSocket (`/ws/v2/sessions/{id}/mirror`), and zero-dependency reference scripts including `examples/scripts/multi-phone-mcp-demo.py` (`#31`, `#51`)
- **Pure-Native Rust + GPU Desktop Mirror (`mgo-desktop`)**: Zero Electron / zero WebView (`winit` + `wgpu`, Metal / DX12 / Vulkan / GLES, ~10 MiB stripped on macOS arm64) with Apple VideoToolbox hardware H.264 decode + BSD-2-Clause `openh264` fallback, frameless transparent phone window, touch-point cursor, calibrated low-latency swipe, keyboard & clipboard WebSocket forwarding, 1–15 multi-grid sizing, and live HiDPI adaptation (`#35`, `#38`, `#42`, `#48`).
- **Shared Mobile Rust Core & Ultra-Thin Native Shells (`mgo-mobile-ffi` + `mobile/`)**: Single panic-safe Rust core (~5.29 MiB stripped for `aarch64-apple-ios`) with C-ABI (iOS SwiftUI + VideoToolbox), UTF-16 JNI (Android Kotlin + `MediaCodec` + `MgoSelfBridgeService`), and C11 N-API (HarmonyOS Phone/Tablet/`2in1` ArkTS + `MgoSelfBridgeExtension`), plus high-risk approval banners, bounded WebSocket reconnect, and HarmonyOS `2in1` keyboard/focus support (`#41`, `#51`).
- **Backends, Multi-Device Isolation & Resilience**:
  - macOS (`MacosDesktopBackend`), Windows (`WindowsDesktopBackend`), Linux (`LinuxDesktopBackend` X11 + Wayland `xdg-desktop-portal` with symlink/TOCTOU containment), Android (`scrcpy-server 5.0.1` + `adb` with 10-Android SCID/port isolation), iOS (CoreMediaIO + VideoToolbox USB mirror + clean-room MIT `ios-runner` XCUITest with zero-AX `/health` & USB capture resilience), HarmonyOS (full `hdc` + `uitest` with `2in1` desktop detection), Direction C `MobileSelfBackend` / `IosSelfBackend`, and Direction D `RemotePeerBackend` with AEAD peer mirror reconnect (`#33`, `#36`, `#37`, `#40`, `#44`, `#46`, `#50`).
- **Security & Determinism**:
  - Loopback-only daemon by default, 0ms human preemption with monotonic `fence_epoch`, 3-state idempotency with permanent `OutcomeUnknown` sealing, 4-layer visual effect verification, redacted JSONL audit logs, daemon-signed single-use HMAC-SHA256 high-risk approval tokens, Ed25519 LAN discovery + 6-digit X25519 pairing (`pairing != authorization`) + mandatory ChaCha20-Poly1305 AEAD & 0ms revocation (`#31`, `#34`, `#37`).
- **Release Packaging & Unified Branding**:
  - 3-OS release workflow with `SHA256SUMS.txt`, fail-closed `scripts/install.sh` and `scripts/install.ps1`, 56-link hardware verification runbook, unified lowercase `mgo` branding across all platforms, and comprehensive `README.md` rewrite (`#39`, `#43`, `#45`).

### Verification Status (Honest Matrix Summary at `794eac6`)
- **Code & 3-OS CI Verified**: **`56/56`** links implemented and deterministically verified across `ubuntu-latest` (+ real `Xvfb`), `windows-latest`, and `macos-latest`, plus 1/5/15-device loopback stress benchmark (`is_mock: true`, WS `p50=1ms / p95=1ms`, `14/14` zero-interference preemption).
- **Real Hardware Verified (`is_mock: false`)**: **`3/56`** named-device links verified (`P0: 1/4`, `Local: 2/7`, `Cross-Device: 1/49`):
  - **A1 (`macOS → macOS`)**: Verified on macOS 15.8.1 arm64 (`#32`, `evidence/a1-macos-local-2026-12-10.md`).
  - **B2 (`macOS → iOS`)**: Verified on macOS 15.8.1 ↔ physical iPhone 12 Pro (iOS 18.7.8) (`#33`, `evidence/b2-mac-iphone-2026-12-10.md`).
  - **C2 (`iOS → iOS`)**: Verified on-device on physical iPhone 12 Pro (iOS 18.7.8) via statically linked `libmgo_mobile_ffi.a` + localhost MIT XCUITest runner (`#47`, `evidence/c2-iphone-self-2026-12-11.md`).
- **Partial Hardware Evidence (Honestly Kept `awaiting_hardware`)**:
  - **D13 (`iOS → macOS`)**: Physical iPhone 12 Pro ↔ Mac pairing, `PairedUnauth` fail-closed checks, ChaCha20-Poly1305 AEAD live mirror/observe/audit, 0ms Mac human preemption, and 0ms peer revocation (`14ms` stream tear-down) verified; full promotion awaits an unlocked Mac console for scratch-window click/text receipts (`#47`, `evidence/d2-iphone-to-mac-2026-12-11.md`).
- **Awaiting Hardware**: Remaining **`53/56`** links remain explicitly marked `awaiting_hardware` in [`docs/phase1-matrix.md`](docs/phase1-matrix.md).
