# Changelog

All notable changes to `mgo` are documented in this file.

The format follows [Keep a Changelog](https://keepachangelog.com/en/1.1.0/), and `mgo` adheres to [Semantic Versioning](https://semver.org/spec/v2.0.0.html).

---

## [Unreleased] — Phase 2 Hardening, Native Packaging, Governance & Real Android/iOS/Dual-Phone Verification

### Added
- **Real-Hardware Verification — B1 (`#60`), C1 (`#61`), D10 (`#62`), D13 (`#67`), and Bidirectional Phone↔Phone D22 (`iOS → Android`) + D20 (`Android → iOS`, this PR)**:
  - **Dual-Phone Simultaneous Mirroring + D22 (`iOS → Android`) + D20 (`Android → iOS`, this PR)**: Verified simultaneous side-by-side mirroring of physical OPPO `PDYM20` (Android 12) + physical iPhone 12 Pro (iOS 18.7.8) in native frameless Retina `mgo.app` (`694×720`, `total_ws_mirror_clients: 2`) with cross-device preemption isolation, AND completed full bidirectional Phone↔Phone verification (`is_mock: false`) via [`examples/scripts/verify-dual-phone-d22-d20.py`](examples/scripts/verify-dual-phone-d22-d20.py):
    - **D22 (`iOS → Android`)**: Physical iPhone 12 Pro (`MgoApp.app`) → physical OPPO `PDYM20` (`remote:node-bb438090:mobile-self:android`) over 6-digit X25519 + ChaCha20-Poly1305 AEAD (`70.7 MB` ciphertext over zero-key byte relay): 4-channel `PairedUnauth` `403`, `1080×2400` AEAD mirror (`non_black_ratio: 0.9999`) & observe, PR #66 target-authoritative cross-peer high-risk approval (`LaunchApp("com.android.settings")` AEAD `403 APPROVAL_REQUIRED` → OPPO loopback HMAC `ApprovalToken` → AEAD forward → `EffectVerdict::Confirmed` + replay dedup), `Key("Home")` `EffectVerdict::Confirmed`, 0ms OPPO preemption (`409 HUMAN_CONTROL_ACTIVE`), 0ms revocation (`604 ms` active stream termination + `403 PEER_REVOKED`), and dual-phone redacted JSONL audits (`10/10` + `15/15`).
    - **D20 (`Android → iOS`)**: Physical OPPO `PDYM20` (`verify_android_ondevice --mode d20`) → physical iPhone 12 Pro (`MgoApp.app` `--peer-bind [::]:17385` + localhost MIT XCUITest `127.0.0.1:8187`, `remote:iphone-d20-target:mobile-self:ios`) over 6-digit X25519 + ChaCha20-Poly1305 AEAD (`16.9 MB` ciphertext over zero-key byte relay): 4-channel `PairedUnauth` `403`, `1170×2532` AEAD mirror (Settings `0.634` / Home `0.994`) & observe, PR #66 target-authoritative cross-peer high-risk approval (`LaunchApp("com.apple.Preferences")` with `app_id: "com.apple.settings"` AEAD `403 APPROVAL_REQUIRED` → iPhone loopback HMAC `ApprovalToken` → AEAD forward → `EffectVerdict::Confirmed` + replay dedup), `Key("Home")` `EffectVerdict::Confirmed`, 0ms iPhone preemption (`409 HUMAN_CONTROL_ACTIVE`), 0ms revocation (`91 ms` active stream termination + `403 PEER_REVOKED`), and dual-phone redacted JSONL audits (`12/12` + `16/16`; [`evidence/d22-d20-iphone-android-dual-2026-12-11.md`](evidence/d22-d20-iphone-android-dual-2026-12-11.md)).
  - **B1 (`macOS → Android`, `#60`)**: Verified end-to-end on physical OPPO `PDYM20` (Android 12) over wired USB `scrcpy 5.0.1` (`1072×2400` live H.264 stream, `frames_dropped: 0`), native binary control, high-risk approval, 0ms preemption, and audit ([`evidence/b1-mac-android-2026-12-11.md`](evidence/b1-mac-android-2026-12-11.md)).
  - **C1 (`Android → Android`, `#61`)**: Verified natively on physical OPPO `PDYM20` via cross-compiled static `aarch64-unknown-linux-musl` `mgo` + loopback self-bridge (`1080×2400` live mirror/observe, approval gate, `LaunchApp`/`Home` `EffectVerdict::Confirmed`, 0ms preemption, and redacted audit; [`evidence/c1-android-self-2026-12-11.md`](evidence/c1-android-self-2026-12-11.md)).
  - **D10 (`Android → macOS`, `#62`)**: Completed full unlocked-Mac real-hardware verification (`is_mock: false`) from physical OPPO `PDYM20` to macOS 15.8.1 via [`examples/scripts/verify-android-d10-to-mac.py`](examples/scripts/verify-android-d10-to-mac.py): 6-digit X25519 pairing + 4-channel `PairedUnauth` fail-closed (`403`), ChaCha20-Poly1305 AEAD live mirror/observe (`1440×900`, `non_black_ratio: 0.997`), remote Tap (with dedup replay) & Text (`"mgo-d10-android"`) with genuine isolated Cocoa scratch-window receipts (`mouse_down_count: 1` @ `[330, 250]`, `key_down_count: 15`, `received_text: "mgo-d10-android"`) and `EffectVerdict::Confirmed`, 0ms Mac human preemption (`409 HUMAN_CONTROL_ACTIVE`), 0ms peer revocation (`6 ms` active stream termination + `403 PEER_REVOKED`), and complete dual-node redacted JSONL audit ([`evidence/d10-android-to-mac-2026-12-11.md`](evidence/d10-android-to-mac-2026-12-11.md)).
  - **D13 (`iOS → macOS`, this PR)**: Completed full unlocked-Mac real-hardware verification (`is_mock: false`) from physical iPhone 12 Pro (iOS 18.7.8, `MgoApp.app` linked against `ed0d961` `libmgo_mobile_ffi.a`) to unlocked macOS 15.8.1 via [`examples/scripts/verify-ios-d2-to-mac.py`](examples/scripts/verify-ios-d2-to-mac.py): Ed25519 UDP discovery (`532 ms`), 6-digit X25519 pairing (`8 ms`) + 4-channel `PairedUnauth` fail-closed (`403`), ChaCha20-Poly1305 AEAD live mirror/observe (`1440×900`), remote Tap (with dedup replay) & Text (`"mgo-d2-ios"`) with genuine isolated Cocoa scratch-window receipts (`mouse_down_count: 1` @ `[330, 250]`, `key_down_count: 10`, `received_text: "mgo-d2-ios"`) and `EffectVerdict::Confirmed`, live PR #66 AEAD-encrypted `403 APPROVAL_REQUIRED` with target `approval_id`, real macOS Calculator remote control (`1024+2048=3072`, `EffectVerdict::Confirmed`), 0ms Mac human preemption (`409 HUMAN_CONTROL_ACTIVE`), 0ms peer revocation (`46 ms` active stream termination + `403 PEER_REVOKED`), complete dual-node redacted JSONL audit, plus same-commit `ed0d961` B2 & C2 regression confirmation ([`evidence/d2-iphone-to-mac-2026-12-11.md`](evidence/d2-iphone-to-mac-2026-12-11.md)).
- **5-iPhone Concurrent UDID Isolation & On-Demand Desktop Approval Bar (`#53`)**:
  - Added per-UDID isolation across up to 5 concurrent iOS devices in `IosBackend` (isolated runner ports, capture pipelines, and session lifecycles).
  - Added a minimalist on-demand high-risk approval bar in `mgo-desktop` with strict per-session approval isolation and cursor resynchronization when the bar opens or closes.
- **Verified `scrcpy 5.0.1` Native Binary Control Wire Routing (`#55`)**:
  - Routed Android touch, scroll, keycode, and Chinese/Unicode clipboard paste commands directly over the verified `scrcpy-server 5.0.1` native binary control wire with bounded write timeouts and serialized clipboard sequences.
- **16 MiB Bounded Audit Log Rotation, Graceful Shutdown & Native macOS `mgo.app` Builder (`#54`)**:
  - Added automatic 16 MiB bounded JSONL audit log rotation in `mgo-core` without losing sequence continuity or redaction guarantees.
  - Added `SIGINT`/`SIGTERM` graceful shutdown draining across `mgo-daemon` and all `ControlBackend` implementations (verified by `crates/mgo-daemon/tests/graceful_shutdown.rs`).
  - Added zero-dependency native macOS `mgo.app` bundle builder ([`scripts/package-macos-app.sh`](scripts/package-macos-app.sh)) with strict `--version` allowlist validation, clean-room `mgo.icns` generation, daemon-aware launcher, and ad-hoc `codesign` support.
- **Clean-Room Linux XDG Desktop Packager & Release Workflow Integration (this PR)**:
  - Added zero-dependency Linux XDG desktop bundle builder ([`scripts/package-linux-desktop.sh`](scripts/package-linux-desktop.sh)) packaging `mgo`, `mgo-desktop`, a clean-room minimalist `mgo.svg` icon, a standards-compliant `mgo.desktop` entry (`Name=mgo`, `Exec=mgo ui`, `StartupWMClass=mgo`, `Categories=Utility;Development;`), and a user-space `install-desktop.sh` helper with strict `--version` / `--arch` allowlist validation.
  - Wired both [`scripts/package-macos-app.sh`](scripts/package-macos-app.sh) (zipped as `mgo-${VERSION}-macos-arm64-app.zip`) and [`scripts/package-linux-desktop.sh`](scripts/package-linux-desktop.sh) (`mgo-${VERSION}-linux-x86_64-desktop.tar.gz`) into [`.github/workflows/release.yml`](.github/workflows/release.yml) and `SHA256SUMS.txt` verification (strictly preserving `push.tags: ['v*']` + `workflow_dispatch` triggers and `--repo "$GH_REPO"`).
- **Automated Zero-GPL License Gate & OSS Governance (`#52`)**:
  - Added zero-dependency Python 3 SPDX expression parser and Cargo lockfile auditor ([`scripts/check-licenses.py`](scripts/check-licenses.py), `--self-test`, `--json`) permanently enforced across all 3 OS jobs in [`.github/workflows/ci.yml`](.github/workflows/ci.yml) alongside `py_compile`, `mgo doctor --json`, and `examples/scripts/multi-phone-mcp-demo.py --mock`.
  - Added root [`LICENSE`](LICENSE) (Apache-2.0), [`SECURITY.md`](SECURITY.md), [`CONTRIBUTING.md`](CONTRIBUTING.md), and [`CHANGELOG.md`](CHANGELOG.md).

### Changed
- **Documentation & Matrix Sync to `9/56` Real Hardware Verified (this PR)**:
  - Promoted **`D22` (`iOS → Android`, Row 51)** and **`D20` (`Android → iOS`, Row 49)** to `verified` in [`docs/phase1-matrix.md`](docs/phase1-matrix.md) and synced [`README.md`](README.md) and [`CHANGELOG.md`](CHANGELOG.md) to **`9/56`** real-hardware verified (`A1`, `B1`, `B2`, `C1`, `C2`, `D10`, `D13`, `D20`, `D22`; P0 `2/4`, Local `3/7`, Cross-Device `6/49`; all 4 directions A / B / C / D plus Phone ↔ Phone bidirectional links real-hardware verified; **`47/56`** `awaiting_hardware`).

### Fixed
- **iOS WebSocket High-Resolution Mirror Frame Size Limit (`mobile/ios/MgoApp/MgoMobileBridge.swift`, `MgoVerifyDriver.swift`, this PR)**:
  - Raised `URLSessionWebSocketTask.maximumMessageSize` from Apple Foundation's 1 MiB default to 16 MiB so full-resolution `1080×2400` Android / `1170×2532` iOS AEAD PNG mirror frames (`1.3–3.3 MiB`) stream cleanly without premature socket closure.
- **Windows `mgo doctor` & CI Script Stability (`#52`, `#54`)**:
  - Enforced UTF-8 subprocess decoding on Windows, prevented `mgo doctor` exit hangs when `adb` server is absent, and bounded pending-approval clear waits in desktop tests for busy Windows CI runners.
- **HarmonyOS `2in1` Pairing Modal Key Isolation (`#52`)**:
  - Prevented `handleKeyEvent` in `mobile/harmonyos/entry/src/main/ets/pages/Index.ets` from forwarding keystrokes or shortcuts to the mirrored device while the pairing modal (`pairingPeerUrl`) is open.
- **MCP Demo Subprocess Cleanup (`#52`)**:
  - Ensured `McpClient.__enter__` in [`examples/scripts/multi-phone-mcp-demo.py`](examples/scripts/multi-phone-mcp-demo.py) cleanly terminates and reaps the spawned `mgo mcp` child process if JSON-RPC initialization fails before `__exit__` runs.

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
