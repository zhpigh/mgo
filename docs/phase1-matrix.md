# mgo v2 Phase 1 Authoritative 42-Link Matrix

All 4 directions (A/B/C/D) and all 6 platforms (`macOS`, `Windows`, `Linux`, `Android`, `iOS`, `HarmonyOS`) are unified under a single `MgoNode` + `ControlBackend` architecture in 5 workspace crates (`mgo-core`, `mgo-backends`, `mgo-daemon`, `mgo-cli`, `mgo-desktop`).

> **Truthful Verification Summary:**
> - **Code & CI Status: `42/42` code-implemented & deterministically/CI-verified** across 3-OS GitHub Actions (`ubuntu-latest` + `Xvfb`, `windows-latest`, `macos-latest`), loopback AEAD peer mesh E2E, HarmonyOS `hdc`+`uitest`, Direction C mobile-self bridges, and mock/smoke suites (with explicit fail-closed boundaries where OS sandboxes disallow hostless/self control).
> - **Real Hardware Verified: `2/42` real-device verified (P0: `1/4`, Local: `1/6`, Cross-Device: `1/36`)** — only **A1** (`macOS → macOS`) and **B2** (`macOS → iOS`) have recorded physical hardware evidence; all other **40/42** rows remain `awaiting_hardware` (see [hardware-verification-runbook.md](./hardware-verification-runbook.md)). **No row below may be marked `verified` in `Real Hardware Verified` without recorded named-device physical hardware evidence.**

## Direction Summary

- **Direction A (Desktop → Self, 3 local links)**: `macOS` (CoreGraphics + `screencapture`), `Windows` (Win32 GDI `BitBlt`/`GetDIBits` + `SendInput` + `Command`/`ShellExecuteW`), `Linux` (pure-Rust `x11rb` `GetImage` + `xtest`, Wayland `WaylandSessionUnsupported` fail-closed) via `TargetKind::LocalDesktop`.
- **Direction C (Phone → Self, 3 local links)**: `Android` (`MobileSelfBackend` + `MgoSelfBridgeService.kt`), `iOS` (`MobileSelfBackend` iOS sandbox fail-closed by design), `HarmonyOS` (`MobileSelfBackend` + `MgoSelfBridgeExtension.ets`) via `TargetKind::LocalMobile` ([evidence/phase1-peer-and-mobile-self-2026-12-11.md](../evidence/phase1-peer-and-mobile-self-2026-12-11.md)).
- **Direction B (Desktop → Attached Phone, 9 cross-device links)**: USB/local attached phone backends (`scrcpy-server 5.0.1` / `adb` across macOS/Windows/Linux, macOS CoreMediaIO + MIT XCUITest runner over Unix `/var/run/usbmuxd` or Windows loopback AMDS `127.0.0.1:27015` TCP usbmuxd, full HarmonyOS `hdc` + `uitest` live capture/UI tree/control in [evidence/harmonyos-backend-code-ready-2026-12-11.md](../evidence/harmonyos-backend-code-ready-2026-12-11.md)) via `TargetKind::AttachedPhone`.
- **Direction D & Cross-Device Mesh (27 remaining cross-device links + remote peer fallback for all 36 pairs)**: Ed25519 LAN discovery + authenticated `PeerRegistry` (`pairing != authorization`, HMAC-SHA256 + ChaCha20-Poly1305 AEAD) + `RemotePeerBackend` (`TargetKind::PairedRemote`), with 0ms remote human preemption enforced by the target `MgoNode` (`crates/mgo-daemon/tests/peer_mesh_e2e.rs`).

## Local Self-Control Links (6 / 42)

| # | Link ID | Direction | Controller → Target | Priority | Transport / Backend | Code & CI Status | Real Hardware Verified |
|---|---|---|---|---|---|---|---|
| 1 | A1 | A (Desktop → Self) | macOS → macOS | P1 | `MacosDesktopBackend` (read-only TCC + CoreGraphics + bounded `screencapture` live mirror + `open -b`) | code+CI verified (`macos-latest`) | verified ([evidence/a1-macos-local-2026-12-10.md](../evidence/a1-macos-local-2026-12-10.md)) |
| 2 | A2 | A (Desktop → Self) | Windows → Windows | P1 | `WindowsDesktopBackend` (Win32 GDI `GetDC`/`BitBlt`/`GetDIBits` PNG stream + `SendInput` + `Command`/`ShellExecuteW`, secure-desktop fail-closed) | code+CI verified (`windows-latest`) | awaiting_hardware |
| 3 | A3 | A (Desktop → Self) | Linux → Linux | P1 | `LinuxDesktopBackend` (pure-Rust `x11rb` `GetImage` PNG stream + `xtest` input + `gtk-launch`/exec; Wayland `WaylandSessionUnsupported` fail-closed) | code+CI verified (`ubuntu-latest` + `Xvfb`) | awaiting_hardware |
| 4 | C1 | C (Phone → Self) | Android → Android | P1 | `MobileSelfBackend` (`app_process` uid 2000 / `MgoSelfBridgeService.kt` loopback bridge) | code+CI verified (3-OS CI) | awaiting_hardware |
| 5 | C2 | C (Phone → Self) | iOS → iOS | P2 | `MobileSelfBackend` (iOS sandbox boundary — explicit fail-closed by design) | code+CI verified (fail-closed by design) | awaiting_hardware |
| 6 | C3 | C (Phone → Self) | HarmonyOS → HarmonyOS | P2 | `MobileSelfBackend` (`uitest` / `MgoSelfBridgeExtension.ets` loopback bridge — fail-closed when bridge absent) | code+CI verified (3-OS CI) | awaiting_hardware |

## Cross-Device Links (36 / 42 — Ordered 6×6 Matrix)

| # | Link ID | Direction | Controller → Target | Priority | Transport / Backend | Code & CI Status | Real Hardware Verified |
|---|---|---|---|---|---|---|---|
| 7 | B1 | B (Desktop → Phone) | macOS → Android | **P0** | `AndroidBackend` (Apache-2.0 `scrcpy-server 5.0.1` + `adb`) | code+CI verified (`macos-latest`) | awaiting_hardware |
| 8 | B2 | B (Desktop → Phone) | macOS → iOS | **P0** | `IosBackend` (CoreMediaIO + VideoToolbox H.264 USB mirror + MIT Apple XCUITest runner over `/var/run/usbmuxd`) | code+CI verified (`macos-latest`) | verified ([evidence/b2-mac-iphone-2026-12-10.md](../evidence/b2-mac-iphone-2026-12-10.md)) |
| 9 | B3 | B (Desktop → Phone) | macOS → HarmonyOS | P1 | `HarmonyOsBackend` (full `hdc` + `uitest` live JPEG/PNG capture, UI tree & injection-safe control) | code+CI verified (`macos-latest`) | awaiting_hardware |
| 10 | B4 | B (Desktop → Phone) | Windows → Android | **P0** | `AndroidBackend` (Apache-2.0 `scrcpy-server 5.0.1` + Windows `adb.exe` / `%LOCALAPPDATA%\Android\Sdk`) | code+CI verified (`windows-latest`) | awaiting_hardware |
| 11 | B5 | B (Desktop → Phone) | Linux → Android | **P0** | `AndroidBackend` (Apache-2.0 `scrcpy-server 5.0.1` + Linux `adb`) | code+CI verified (`ubuntu-latest`) | awaiting_hardware |
| 12 | B6 | B (Desktop → Phone) | Windows → iOS | P2 | `IosBackend` (Windows loopback-only AMDS `127.0.0.1:27015` TCP `usbmuxd` + XCUITest runner; strictly fail-closed when AMDS/runner absent) / `RemotePeerBackend` | code+CI verified (`windows-latest`) | awaiting_hardware |
| 13 | B7 | B (Desktop → Phone) | Windows → HarmonyOS | P1 | `HarmonyOsBackend` (full `hdc.exe` + `uitest` capture, UI tree & injection-safe control) | code+CI verified (`windows-latest`) | awaiting_hardware |
| 14 | B8 | B (Desktop → Phone) | Linux → iOS | P2 | `IosBackend` (explicit fail-closed on Linux) / `RemotePeerBackend` | code+CI verified (fail-closed on Linux / peer relay) | awaiting_hardware |
| 15 | B9 | B (Desktop → Phone) | Linux → HarmonyOS | P1 | `HarmonyOsBackend` (full `hdc` + `uitest` capture, UI tree & injection-safe control) | code+CI verified (`ubuntu-latest`) | awaiting_hardware |
| 16 | D1 | D (Desktop ↔ Desktop) | macOS → Windows | P1 | `RemotePeerBackend` (AEAD) → remote `WindowsDesktopBackend` | code+CI verified (3-OS CI + `peer_mesh_e2e`) | awaiting_hardware |
| 17 | D2 | D (Desktop ↔ Desktop) | macOS → Linux | P1 | `RemotePeerBackend` (AEAD) → remote `LinuxDesktopBackend` | code+CI verified (3-OS CI + `peer_mesh_e2e`) | awaiting_hardware |
| 18 | D3 | D (Desktop ↔ Desktop) | macOS → macOS (remote) | P1 | `RemotePeerBackend` (AEAD) → remote `MacosDesktopBackend` | code+CI verified (3-OS CI + `peer_mesh_e2e`) | awaiting_hardware |
| 19 | D4 | D (Desktop ↔ Desktop) | Windows → macOS | P1 | `RemotePeerBackend` (AEAD) → remote `MacosDesktopBackend` | code+CI verified (3-OS CI + `peer_mesh_e2e`) | awaiting_hardware |
| 20 | D5 | D (Desktop ↔ Desktop) | Windows → Linux | P1 | `RemotePeerBackend` (AEAD) → remote `LinuxDesktopBackend` | code+CI verified (3-OS CI + `peer_mesh_e2e`) | awaiting_hardware |
| 21 | D6 | D (Desktop ↔ Desktop) | Windows → Windows (remote) | P1 | `RemotePeerBackend` (AEAD) → remote `WindowsDesktopBackend` | code+CI verified (3-OS CI + `peer_mesh_e2e`) | awaiting_hardware |
| 22 | D7 | D (Desktop ↔ Desktop) | Linux → macOS | P1 | `RemotePeerBackend` (AEAD) → remote `MacosDesktopBackend` | code+CI verified (3-OS CI + `peer_mesh_e2e`) | awaiting_hardware |
| 23 | D8 | D (Desktop ↔ Desktop) | Linux → Windows | P1 | `RemotePeerBackend` (AEAD) → remote `WindowsDesktopBackend` | code+CI verified (3-OS CI + `peer_mesh_e2e`) | awaiting_hardware |
| 24 | D9 | D (Desktop ↔ Desktop) | Linux → Linux (remote) | P1 | `RemotePeerBackend` (AEAD) → remote `LinuxDesktopBackend` | code+CI verified (3-OS CI + `peer_mesh_e2e`) | awaiting_hardware |
| 25 | D10 | D (Phone → Desktop) | Android → macOS | P1 | `RemotePeerBackend` (AEAD) → remote `MacosDesktopBackend` | code+CI verified (3-OS CI + `peer_mesh_e2e`) | awaiting_hardware |
| 26 | D11 | D (Phone → Desktop) | Android → Windows | P1 | `RemotePeerBackend` (AEAD) → remote `WindowsDesktopBackend` | code+CI verified (3-OS CI + `peer_mesh_e2e`) | awaiting_hardware |
| 27 | D12 | D (Phone → Desktop) | Android → Linux | P1 | `RemotePeerBackend` (AEAD) → remote `LinuxDesktopBackend` | code+CI verified (3-OS CI + `peer_mesh_e2e`) | awaiting_hardware |
| 28 | D13 | D (Phone → Desktop) | iOS → macOS | P1 | `RemotePeerBackend` (AEAD) → remote `MacosDesktopBackend` | code+CI verified (3-OS CI + `peer_mesh_e2e`) | awaiting_hardware |
| 29 | D14 | D (Phone → Desktop) | iOS → Windows | P1 | `RemotePeerBackend` (AEAD) → remote `WindowsDesktopBackend` | code+CI verified (3-OS CI + `peer_mesh_e2e`) | awaiting_hardware |
| 30 | D15 | D (Phone → Desktop) | iOS → Linux | P1 | `RemotePeerBackend` (AEAD) → remote `LinuxDesktopBackend` | code+CI verified (3-OS CI + `peer_mesh_e2e`) | awaiting_hardware |
| 31 | D16 | D (Phone → Desktop) | HarmonyOS → macOS | P1 | `RemotePeerBackend` (AEAD) → remote `MacosDesktopBackend` | code+CI verified (3-OS CI + `peer_mesh_e2e`) | awaiting_hardware |
| 32 | D17 | D (Phone → Desktop) | HarmonyOS → Windows | P1 | `RemotePeerBackend` (AEAD) → remote `WindowsDesktopBackend` | code+CI verified (3-OS CI + `peer_mesh_e2e`) | awaiting_hardware |
| 33 | D18 | D (Phone → Desktop) | HarmonyOS → Linux | P1 | `RemotePeerBackend` (AEAD) → remote `LinuxDesktopBackend` | code+CI verified (3-OS CI + `peer_mesh_e2e`) | awaiting_hardware |
| 34 | D19 | D (Phone ↔ Phone) | Android → Android (remote) | P2 | `RemotePeerBackend` (AEAD) → remote Android node | code+CI verified (3-OS CI + `peer_mesh_e2e`) | awaiting_hardware |
| 35 | D20 | D (Phone ↔ Phone) | Android → iOS | P2 | `RemotePeerBackend` (AEAD) → remote iOS node (fail-closed) | code+CI verified (fail-closed on target) | awaiting_hardware |
| 36 | D21 | D (Phone ↔ Phone) | Android → HarmonyOS | P2 | `RemotePeerBackend` (AEAD) → remote HarmonyOS node | code+CI verified (3-OS CI + `peer_mesh_e2e`) | awaiting_hardware |
| 37 | D22 | D (Phone ↔ Phone) | iOS → Android | P2 | `RemotePeerBackend` (AEAD) → remote Android node | code+CI verified (3-OS CI + `peer_mesh_e2e`) | awaiting_hardware |
| 38 | D23 | D (Phone ↔ Phone) | iOS → iOS (remote) | P2 | `RemotePeerBackend` (AEAD) → remote iOS node (fail-closed) | code+CI verified (fail-closed on target) | awaiting_hardware |
| 39 | D24 | D (Phone ↔ Phone) | iOS → HarmonyOS | P2 | `RemotePeerBackend` (AEAD) → remote HarmonyOS node | code+CI verified (3-OS CI + `peer_mesh_e2e`) | awaiting_hardware |
| 40 | D25 | D (Phone ↔ Phone) | HarmonyOS → Android | P2 | `RemotePeerBackend` (AEAD) → remote Android node | code+CI verified (3-OS CI + `peer_mesh_e2e`) | awaiting_hardware |
| 41 | D26 | D (Phone ↔ Phone) | HarmonyOS → iOS | P2 | `RemotePeerBackend` (AEAD) → remote iOS node (fail-closed) | code+CI verified (fail-closed on target) | awaiting_hardware |
| 42 | D27 | D (Phone ↔ Phone) | HarmonyOS → HarmonyOS (remote) | P2 | `RemotePeerBackend` (AEAD) → remote HarmonyOS node | code+CI verified (3-OS CI + `peer_mesh_e2e`) | awaiting_hardware |

## Totals

- **Code & CI Status**: `42/42` code-implemented & deterministically/CI-verified across 3-OS CI (including explicit fail-closed boundaries for iOS self-control C2, Linux→iOS B8, and remote iOS target D20/D23/D26)
- **Real Hardware Verified**:
  - Local links: `1/6` hardware-verified (`A1` verified; `A2`/`A3`/`C1`/`C2`/`C3` `awaiting_hardware`)
  - Cross-device links: `1/36` hardware-verified (P0 `B1`/`B2`/`B4`/`B5`: `1/4` — `B2` verified; `B1`/`B4`/`B5` and all other 32 cross-device links `awaiting_hardware`)
  - **Grand total: `2/42` real-hardware verified (`40/42` `awaiting_hardware`)**
