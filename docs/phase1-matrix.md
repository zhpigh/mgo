# mgo v2 Phase 1 Authoritative 56-Link Matrix (7 OSes)

All 4 directions (A/B/C/D) and all **7 operating systems** — **4 Desktop OSes** (`macOS`, `Windows`, `Linux`, `HarmonyOS Desktop`) + **3 Mobile OSes** (`iOS`, `Android`, `HarmonyOS Mobile`) — are unified under a single `MgoNode` + `ControlBackend` architecture in the workspace (`mgo-core`, `mgo-backends`, `mgo-daemon`, `mgo-cli`, `mgo-desktop`, `mgo-mobile-ffi`).

> **Truthful Verification Summary:**
> - **Code & CI Status: `56/56` code-implemented & deterministically/CI-verified** across 3-OS GitHub Actions (`ubuntu-latest` + `Xvfb`, `windows-latest`, `macos-latest`), loopback AEAD peer mesh E2E, HarmonyOS `hdc`+`uitest` (with `const.product.devicetype` Mobile vs `2in1`/Desktop form-factor detection), Direction C mobile-self bridges, and mock/smoke suites (with explicit fail-closed boundaries where OS sandboxes disallow hostless/self control).
> - **Real Hardware Verified: `4/56` real-device verified (P0: `2/4`, Local: `2/7`, Cross-Device: `2/49`)** — **A1** (`macOS → macOS`), **B1** (`macOS → Android`, OPPO `PDYM20` Android 12), **B2** (`macOS → iOS`, iPhone 12 Pro), and **C2** (`iOS → iOS`, iPhone 12 Pro on-device `libmgo_mobile_ffi.a` + localhost XCUITest loopback) have recorded physical hardware evidence; all other **52/56** rows remain `awaiting_hardware` (including **D13** `iOS → macOS`, where physical iPhone 12 Pro ↔ Mac pairing/AEAD/preemption/revocation passed but scratch-window click/text receipts await an unlocked Mac console — see [evidence/d2-iphone-to-mac-2026-12-11.md](../evidence/d2-iphone-to-mac-2026-12-11.md) and [hardware-verification-runbook.md](./hardware-verification-runbook.md)). **No row below may be marked `verified` in `Real Hardware Verified` without recorded named-device physical hardware evidence.**

## Direction Summary

- **Direction A (Desktop → Self, 4 local links)**: `macOS` (CoreGraphics + `screencapture`), `Windows` (Win32 GDI `BitBlt`/`GetDIBits` + `SendInput` + `Command`/`ShellExecuteW`), `Linux` (pure-Rust `x11rb` `GetImage` + `xtest`, Wayland `WaylandSessionUnsupported` fail-closed), and `HarmonyOS Desktop` (`2in1`/PC via `HarmonyOsBackend` / `MobileSelfBackend` bridge, fail-closed when bridge absent).
- **Direction C (Mobile → Self, 3 local links)**: `Android` (`MobileSelfBackend` + `MgoSelfBridgeService.kt`), `iOS` (`IosSelfBackend` via Developer Mode localhost `MgoRunnerServer` on `127.0.0.1:8187`, fail-closed when runner absent — real-device verified on iPhone 12 Pro in [evidence/c2-iphone-self-2026-12-11.md](../evidence/c2-iphone-self-2026-12-11.md)), and `HarmonyOS Mobile` (`MobileSelfBackend` + `MgoSelfBridgeExtension.ets`) via `TargetKind::LocalMobile` ([evidence/phase1-peer-and-mobile-self-2026-12-11.md](../evidence/phase1-peer-and-mobile-self-2026-12-11.md)).
- **Direction B (Desktop → Attached Mobile, 4 × 3 = 12 cross-device links)**: USB/local attached phone backends (`scrcpy-server 5.0.1` / `adb` across macOS/Windows/Linux/HarmonyOS Desktop, macOS CoreMediaIO + MIT XCUITest runner over Unix `/var/run/usbmuxd` or Windows loopback AMDS `127.0.0.1:27015` TCP usbmuxd, full HarmonyOS `hdc` + `uitest` live capture/UI tree/control in [evidence/harmonyos-backend-code-ready-2026-12-11.md](../evidence/harmonyos-backend-code-ready-2026-12-11.md)) with `RemotePeerBackend` fallback for non-native USB pairs.
- **Direction D & Cross-Device Mesh (37 remaining cross-device links: 16 Desktop↔Desktop + 12 Mobile→Desktop + 9 Mobile↔Mobile, plus remote peer fallback for all 49 directed pairs)**: Ed25519 LAN discovery + authenticated `PeerRegistry` (`pairing != authorization`, HMAC-SHA256 + ChaCha20-Poly1305 AEAD) + `RemotePeerBackend` (`TargetKind::PairedRemote`), with 0ms remote human preemption enforced by the target `MgoNode` (`crates/mgo-daemon/tests/peer_mesh_e2e.rs`), plus direct `hdc` (`const.product.devicetype=2in1` → `harmonyos-desktop`) attachment from macOS/Windows/Linux/HarmonyOS Desktop hosts.

## Local Self-Control Links (7 / 56)

| # | Link ID | Direction | Controller → Target | Priority | Transport / Backend | Code & CI Status | Real Hardware Verified |
|---|---|---|---|---|---|---|---|
| 1 | A1 | A (Desktop → Self) | macOS → macOS | P1 | `MacosDesktopBackend` (read-only TCC + CoreGraphics + bounded `screencapture` live mirror + `open -b`) | code+CI verified (`macos-latest`) | verified ([evidence/a1-macos-local-2026-12-10.md](../evidence/a1-macos-local-2026-12-10.md)) |
| 2 | A2 | A (Desktop → Self) | Windows → Windows | P1 | `WindowsDesktopBackend` (Win32 GDI `GetDC`/`BitBlt`/`GetDIBits` PNG stream + `SendInput` + `Command`/`ShellExecuteW`, secure-desktop fail-closed) | code+CI verified (`windows-latest`) | awaiting_hardware |
| 3 | A3 | A (Desktop → Self) | Linux → Linux | P1 | `LinuxDesktopBackend` (pure-Rust `x11rb` `GetImage` PNG stream + `xtest` input + `gtk-launch`/exec; Wayland `WaylandSessionUnsupported` fail-closed) | code+CI verified (`ubuntu-latest` + `Xvfb`) | awaiting_hardware |
| 4 | A4 | A (Desktop → Self) | HarmonyOS Desktop → HarmonyOS Desktop | P1 | `HarmonyOsBackend` (`const.product.devicetype=2in1` → `harmonyos-desktop`) / `MobileSelfBackend` (`MgoSelfBridgeExtension.ets` loopback bridge — fail-closed when bridge absent) | code+CI verified (3-OS CI) | awaiting_hardware |
| 5 | C1 | C (Mobile → Self) | Android → Android | P1 | `MobileSelfBackend` (`app_process` uid 2000 / `MgoSelfBridgeService.kt` loopback bridge) | code+CI verified (3-OS CI) | awaiting_hardware |
| 6 | C2 | C (Mobile → Self) | iOS → iOS | P2 | `IosSelfBackend` (Developer Mode localhost MIT `MgoRunnerServer` on `127.0.0.1:8187`; fail-closed when runner absent) | code+CI verified (fail-closed without runner) | verified ([evidence/c2-iphone-self-2026-12-11.md](../evidence/c2-iphone-self-2026-12-11.md)) |
| 7 | C3 | C (Mobile → Self) | HarmonyOS Mobile → HarmonyOS Mobile | P2 | `MobileSelfBackend` (`uitest` / `MgoSelfBridgeExtension.ets` loopback bridge — fail-closed when bridge absent) | code+CI verified (3-OS CI) | awaiting_hardware |

## Cross-Device Links (49 / 56 — Ordered 7×7 Matrix)

| # | Link ID | Direction | Controller → Target | Priority | Transport / Backend | Code & CI Status | Real Hardware Verified |
|---|---|---|---|---|---|---|---|
| 8 | B1 | B (Desktop → Mobile) | macOS → Android | **P0** | `AndroidBackend` (Apache-2.0 `scrcpy-server 5.0.1` + `adb`) | code+CI verified (`macos-latest`) | verified ([evidence/b1-mac-android-2026-12-11.md](../evidence/b1-mac-android-2026-12-11.md)) |
| 9 | B2 | B (Desktop → Mobile) | macOS → iOS | **P0** | `IosBackend` (CoreMediaIO + VideoToolbox H.264 USB mirror + MIT Apple XCUITest runner over `/var/run/usbmuxd`) | code+CI verified (`macos-latest`) | verified ([evidence/b2-mac-iphone-2026-12-10.md](../evidence/b2-mac-iphone-2026-12-10.md)) |
| 10 | B3 | B (Desktop → Mobile) | macOS → HarmonyOS Mobile | P1 | `HarmonyOsBackend` (full `hdc` + `uitest` live capture, UI tree & injection-safe control; `const.product.devicetype=phone` → `harmony_os`) | code+CI verified (`macos-latest`) | awaiting_hardware |
| 11 | B4 | B (Desktop → Mobile) | Windows → Android | **P0** | `AndroidBackend` (Apache-2.0 `scrcpy-server 5.0.1` + Windows `adb.exe` / `%LOCALAPPDATA%\Android\Sdk`) | code+CI verified (`windows-latest`) | awaiting_hardware |
| 12 | B5 | B (Desktop → Mobile) | Linux → Android | **P0** | `AndroidBackend` (Apache-2.0 `scrcpy-server 5.0.1` + Linux `adb`) | code+CI verified (`ubuntu-latest`) | awaiting_hardware |
| 13 | B6 | B (Desktop → Mobile) | Windows → iOS | P2 | `IosBackend` (Windows loopback-only AMDS `127.0.0.1:27015` TCP `usbmuxd` + XCUITest runner; strictly fail-closed when AMDS/runner absent) / `RemotePeerBackend` | code+CI verified (`windows-latest`) | awaiting_hardware |
| 14 | B7 | B (Desktop → Mobile) | Windows → HarmonyOS Mobile | P1 | `HarmonyOsBackend` (full `hdc.exe` + `uitest` capture, UI tree & injection-safe control; `devicetype=phone`) | code+CI verified (`windows-latest`) | awaiting_hardware |
| 15 | B8 | B (Desktop → Mobile) | Linux → iOS | P2 | `IosBackend` (explicit fail-closed on Linux) / `RemotePeerBackend` | code+CI verified (fail-closed on Linux / peer relay) | awaiting_hardware |
| 16 | B9 | B (Desktop → Mobile) | Linux → HarmonyOS Mobile | P1 | `HarmonyOsBackend` (full `hdc` + `uitest` capture, UI tree & injection-safe control; `devicetype=phone`) | code+CI verified (`ubuntu-latest`) | awaiting_hardware |
| 17 | B10 | B (Desktop → Mobile) | HarmonyOS Desktop → Android | P1 | `AndroidBackend` (`adb` + `scrcpy-server`) / `RemotePeerBackend` (AEAD) → remote Android node | code+CI verified (3-OS CI + `peer_mesh_e2e`) | awaiting_hardware |
| 18 | B11 | B (Desktop → Mobile) | HarmonyOS Desktop → iOS | P2 | `IosBackend` (explicit fail-closed on non-macOS) / `RemotePeerBackend` (AEAD) via paired macOS host | code+CI verified (fail-closed / peer relay) | awaiting_hardware |
| 19 | B12 | B (Desktop → Mobile) | HarmonyOS Desktop → HarmonyOS Mobile | P1 | `HarmonyOsBackend` (`hdc` + `uitest`, `devicetype=phone`) / `RemotePeerBackend` (AEAD) → remote HarmonyOS Mobile node | code+CI verified (3-OS CI + `peer_mesh_e2e`) | awaiting_hardware |
| 20 | D1 | D (Desktop ↔ Desktop) | macOS → Windows | P1 | `RemotePeerBackend` (AEAD) → remote `WindowsDesktopBackend` | code+CI verified (3-OS CI + `peer_mesh_e2e`) | awaiting_hardware |
| 21 | D2 | D (Desktop ↔ Desktop) | macOS → Linux | P1 | `RemotePeerBackend` (AEAD) → remote `LinuxDesktopBackend` | code+CI verified (3-OS CI + `peer_mesh_e2e`) | awaiting_hardware |
| 22 | D3 | D (Desktop ↔ Desktop) | macOS → macOS (remote) | P1 | `RemotePeerBackend` (AEAD) → remote `MacosDesktopBackend` | code+CI verified (3-OS CI + `peer_mesh_e2e`) | awaiting_hardware |
| 23 | D4 | D (Desktop ↔ Desktop) | Windows → macOS | P1 | `RemotePeerBackend` (AEAD) → remote `MacosDesktopBackend` | code+CI verified (3-OS CI + `peer_mesh_e2e`) | awaiting_hardware |
| 24 | D5 | D (Desktop ↔ Desktop) | Windows → Linux | P1 | `RemotePeerBackend` (AEAD) → remote `LinuxDesktopBackend` | code+CI verified (3-OS CI + `peer_mesh_e2e`) | awaiting_hardware |
| 25 | D6 | D (Desktop ↔ Desktop) | Windows → Windows (remote) | P1 | `RemotePeerBackend` (AEAD) → remote `WindowsDesktopBackend` | code+CI verified (3-OS CI + `peer_mesh_e2e`) | awaiting_hardware |
| 26 | D7 | D (Desktop ↔ Desktop) | Linux → macOS | P1 | `RemotePeerBackend` (AEAD) → remote `MacosDesktopBackend` | code+CI verified (3-OS CI + `peer_mesh_e2e`) | awaiting_hardware |
| 27 | D8 | D (Desktop ↔ Desktop) | Linux → Windows | P1 | `RemotePeerBackend` (AEAD) → remote `WindowsDesktopBackend` | code+CI verified (3-OS CI + `peer_mesh_e2e`) | awaiting_hardware |
| 28 | D9 | D (Desktop ↔ Desktop) | Linux → Linux (remote) | P1 | `RemotePeerBackend` (AEAD) → remote `LinuxDesktopBackend` | code+CI verified (3-OS CI + `peer_mesh_e2e`) | awaiting_hardware |
| 29 | D28 | D (Desktop ↔ Desktop) | macOS → HarmonyOS Desktop | P1 | `HarmonyOsBackend` (`hdc` `const.product.devicetype=2in1` → `harmonyos-desktop`) / `RemotePeerBackend` (AEAD) | code+CI verified (`macos-latest` + `peer_mesh_e2e`) | awaiting_hardware |
| 30 | D29 | D (Desktop ↔ Desktop) | Windows → HarmonyOS Desktop | P1 | `HarmonyOsBackend` (`hdc.exe` `const.product.devicetype=2in1` → `harmonyos-desktop`) / `RemotePeerBackend` (AEAD) | code+CI verified (`windows-latest` + `peer_mesh_e2e`) | awaiting_hardware |
| 31 | D30 | D (Desktop ↔ Desktop) | Linux → HarmonyOS Desktop | P1 | `HarmonyOsBackend` (`hdc` `const.product.devicetype=2in1` → `harmonyos-desktop`) / `RemotePeerBackend` (AEAD) | code+CI verified (`ubuntu-latest` + `peer_mesh_e2e`) | awaiting_hardware |
| 32 | D31 | D (Desktop ↔ Desktop) | HarmonyOS Desktop → macOS | P1 | `RemotePeerBackend` (AEAD) → remote `MacosDesktopBackend` | code+CI verified (3-OS CI + `peer_mesh_e2e`) | awaiting_hardware |
| 33 | D32 | D (Desktop ↔ Desktop) | HarmonyOS Desktop → Windows | P1 | `RemotePeerBackend` (AEAD) → remote `WindowsDesktopBackend` | code+CI verified (3-OS CI + `peer_mesh_e2e`) | awaiting_hardware |
| 34 | D33 | D (Desktop ↔ Desktop) | HarmonyOS Desktop → Linux | P1 | `RemotePeerBackend` (AEAD) → remote `LinuxDesktopBackend` | code+CI verified (3-OS CI + `peer_mesh_e2e`) | awaiting_hardware |
| 35 | D34 | D (Desktop ↔ Desktop) | HarmonyOS Desktop → HarmonyOS Desktop (remote) | P1 | `HarmonyOsBackend` (`hdc` `2in1` → `harmonyos-desktop`) / `RemotePeerBackend` (AEAD) → remote HarmonyOS Desktop node | code+CI verified (3-OS CI + `peer_mesh_e2e`) | awaiting_hardware |
| 36 | D10 | D (Mobile → Desktop) | Android → macOS | P1 | `RemotePeerBackend` (AEAD) → remote `MacosDesktopBackend` | code+CI verified (3-OS CI + `peer_mesh_e2e`) | awaiting_hardware |
| 37 | D11 | D (Mobile → Desktop) | Android → Windows | P1 | `RemotePeerBackend` (AEAD) → remote `WindowsDesktopBackend` | code+CI verified (3-OS CI + `peer_mesh_e2e`) | awaiting_hardware |
| 38 | D12 | D (Mobile → Desktop) | Android → Linux | P1 | `RemotePeerBackend` (AEAD) → remote `LinuxDesktopBackend` | code+CI verified (3-OS CI + `peer_mesh_e2e`) | awaiting_hardware |
| 39 | D13 | D (Mobile → Desktop) | iOS → macOS | P1 | `RemotePeerBackend` (AEAD) → remote `MacosDesktopBackend` | code+CI verified (3-OS CI + `peer_mesh_e2e`) | awaiting_hardware (partial physical iPhone 12 Pro ↔ Mac AEAD/preemption/revocation verified; awaiting unlocked Mac console for scratch receipts — [evidence/d2-iphone-to-mac-2026-12-11.md](../evidence/d2-iphone-to-mac-2026-12-11.md)) |
| 40 | D14 | D (Mobile → Desktop) | iOS → Windows | P1 | `RemotePeerBackend` (AEAD) → remote `WindowsDesktopBackend` | code+CI verified (3-OS CI + `peer_mesh_e2e`) | awaiting_hardware |
| 41 | D15 | D (Mobile → Desktop) | iOS → Linux | P1 | `RemotePeerBackend` (AEAD) → remote `LinuxDesktopBackend` | code+CI verified (3-OS CI + `peer_mesh_e2e`) | awaiting_hardware |
| 42 | D16 | D (Mobile → Desktop) | HarmonyOS Mobile → macOS | P1 | `RemotePeerBackend` (AEAD) → remote `MacosDesktopBackend` | code+CI verified (3-OS CI + `peer_mesh_e2e`) | awaiting_hardware |
| 43 | D17 | D (Mobile → Desktop) | HarmonyOS Mobile → Windows | P1 | `RemotePeerBackend` (AEAD) → remote `WindowsDesktopBackend` | code+CI verified (3-OS CI + `peer_mesh_e2e`) | awaiting_hardware |
| 44 | D18 | D (Mobile → Desktop) | HarmonyOS Mobile → Linux | P1 | `RemotePeerBackend` (AEAD) → remote `LinuxDesktopBackend` | code+CI verified (3-OS CI + `peer_mesh_e2e`) | awaiting_hardware |
| 45 | D35 | D (Mobile → Desktop) | Android → HarmonyOS Desktop | P1 | `RemotePeerBackend` (AEAD) → remote HarmonyOS Desktop node | code+CI verified (3-OS CI + `peer_mesh_e2e`) | awaiting_hardware |
| 46 | D36 | D (Mobile → Desktop) | iOS → HarmonyOS Desktop | P1 | `RemotePeerBackend` (AEAD) → remote HarmonyOS Desktop node | code+CI verified (3-OS CI + `peer_mesh_e2e`) | awaiting_hardware |
| 47 | D37 | D (Mobile → Desktop) | HarmonyOS Mobile → HarmonyOS Desktop | P1 | `RemotePeerBackend` (AEAD) → remote HarmonyOS Desktop node | code+CI verified (3-OS CI + `peer_mesh_e2e`) | awaiting_hardware |
| 48 | D19 | D (Mobile ↔ Mobile) | Android → Android (remote) | P2 | `RemotePeerBackend` (AEAD) → remote Android node | code+CI verified (3-OS CI + `peer_mesh_e2e`) | awaiting_hardware |
| 49 | D20 | D (Mobile ↔ Mobile) | Android → iOS | P2 | `RemotePeerBackend` (AEAD) → remote iOS node (fail-closed) | code+CI verified (fail-closed on target) | awaiting_hardware |
| 50 | D21 | D (Mobile ↔ Mobile) | Android → HarmonyOS Mobile | P2 | `RemotePeerBackend` (AEAD) → remote HarmonyOS Mobile node | code+CI verified (3-OS CI + `peer_mesh_e2e`) | awaiting_hardware |
| 51 | D22 | D (Mobile ↔ Mobile) | iOS → Android | P2 | `RemotePeerBackend` (AEAD) → remote Android node | code+CI verified (3-OS CI + `peer_mesh_e2e`) | awaiting_hardware |
| 52 | D23 | D (Mobile ↔ Mobile) | iOS → iOS (remote) | P2 | `RemotePeerBackend` (AEAD) → remote iOS node (fail-closed) | code+CI verified (fail-closed on target) | awaiting_hardware |
| 53 | D24 | D (Mobile ↔ Mobile) | iOS → HarmonyOS Mobile | P2 | `RemotePeerBackend` (AEAD) → remote HarmonyOS Mobile node | code+CI verified (3-OS CI + `peer_mesh_e2e`) | awaiting_hardware |
| 54 | D25 | D (Mobile ↔ Mobile) | HarmonyOS Mobile → Android | P2 | `RemotePeerBackend` (AEAD) → remote Android node | code+CI verified (3-OS CI + `peer_mesh_e2e`) | awaiting_hardware |
| 55 | D26 | D (Mobile ↔ Mobile) | HarmonyOS Mobile → iOS | P2 | `RemotePeerBackend` (AEAD) → remote iOS node (fail-closed) | code+CI verified (fail-closed on target) | awaiting_hardware |
| 56 | D27 | D (Mobile ↔ Mobile) | HarmonyOS Mobile → HarmonyOS Mobile (remote) | P2 | `RemotePeerBackend` (AEAD) → remote HarmonyOS Mobile node | code+CI verified (3-OS CI + `peer_mesh_e2e`) | awaiting_hardware |

## Totals

- **OS Coverage**: `7` OSes = `4` Desktop OSes (`macOS`, `Windows`, `Linux`, `HarmonyOS Desktop`) + `3` Mobile OSes (`iOS`, `Android`, `HarmonyOS Mobile`)
- **Code & CI Status**: `56/56` code-implemented & deterministically/CI-verified across 3-OS CI (including explicit fail-closed boundaries for iOS self-control `C2`, non-macOS→iOS `B8`/`B11`, and remote iOS targets `D20`/`D23`/`D26`)
- **Real Hardware Verified**:
  - Local links: `2/7` hardware-verified (`A1`, `C2` verified; `A2`/`A3`/`A4`/`C1`/`C3` `awaiting_hardware`)
  - Cross-device links: `2/49` hardware-verified (P0 `B1`/`B2`/`B4`/`B5`: `2/4` — `B1`, `B2` verified; `D13` partial hardware evidence recorded awaiting unlocked Mac console; `B4`/`B5` and all other 44 cross-device links `awaiting_hardware`)
  - **Grand total: `4/56` real-hardware verified (`52/56` `awaiting_hardware`)**
