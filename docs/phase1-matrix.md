# mgo v2 Phase 1 Authoritative 42-Link Matrix

All 4 directions (A/B/C/D) and all 6 platforms (`macOS`, `Windows`, `Linux`, `Android`, `iOS`, `HarmonyOS`) are unified under a single `MgoNode` + `ControlBackend` architecture in 5 workspace crates (`mgo-core`, `mgo-backends`, `mgo-daemon`, `mgo-cli`, `mgo-desktop`).

> **Truthful Real-Hardware Verification Summary: `2/42` real-device verified (P0: `1/4`, Local: `1/6`, Cross-Device: `1/36`).**
> Synthetic `--mock` runs and 3-OS GitHub Actions CI (`ubuntu-latest` + `Xvfb`, `windows-latest`, `macos-latest`) verify compilation, protocol invariants, native backend capture/input paths, and multi-direction wiring. **No row below may be marked `verified` in the `Real Hardware Verified` column without recorded named-device physical hardware evidence.**

## Direction Summary

- **Direction A (Desktop → Self, 3 local links)**: `macOS` (CoreGraphics + `screencapture`), `Windows` (Win32 GDI `BitBlt`/`GetDIBits` + `SendInput` + `ShellExecuteW`), `Linux` (pure-Rust `x11rb` `GetImage` + `xtest`, Wayland fail-closed) via `TargetKind::LocalDesktop`.
- **Direction C (Phone → Self, 3 local links)**: `Android`, `iOS`, `HarmonyOS` via `TargetKind::LocalMobile`.
- **Direction B (Desktop → Attached Phone, 9 cross-device links)**: USB/local attached phone backends (`scrcpy-server 5.0.1` / `adb` across macOS/Windows/Linux, macOS CoreMediaIO + MIT XCUITest runner over Unix `/var/run/usbmuxd` or Windows AMDS `127.0.0.1:27015` TCP usbmuxd, `hdc`) via `TargetKind::AttachedPhone`.
- **Direction D & Cross-Device Mesh (27 remaining cross-device links + remote peer fallback for all 36 pairs)**: Authenticated `PeerRegistry` (`pairing != authorization`, HMAC-SHA256 + ChaCha20-Poly1305 AEAD) + `RemotePeerBackend` (`TargetKind::PairedRemote`), with 0ms remote human preemption enforced by the target `MgoNode`.

## Local Self-Control Links (6 / 42)

| # | Link ID | Direction | Controller → Target | Priority | Transport / Backend | Code & CI Status | Real Hardware Verified |
|---|---|---|---|---|---|---|---|
| 1 | A1 | A (Desktop → Self) | macOS → macOS | P1 | `MacosDesktopBackend` (read-only TCC + CoreGraphics + bounded `screencapture` live mirror + `open -b`) | code+CI verified (`macos-latest`) | verified ([evidence/a1-macos-local-2026-12-10.md](../evidence/a1-macos-local-2026-12-10.md)) |
| 2 | A2 | A (Desktop → Self) | Windows → Windows | P1 | `WindowsDesktopBackend` (Win32 GDI `GetDC`/`BitBlt`/`GetDIBits` PNG stream + `SendInput` + `Command`/`ShellExecuteW`) | code+CI ready (`windows-latest`) / awaiting hardware | unverified |
| 3 | A3 | A (Desktop → Self) | Linux → Linux | P1 | `LinuxDesktopBackend` (pure-Rust `x11rb` `GetImage` PNG stream + `xtest` input + `gtk-launch`/exec; Wayland `WaylandSessionUnsupported` fail-closed) | code+CI ready (`ubuntu-latest` + `Xvfb`) / awaiting hardware | unverified |
| 4 | C1 | C (Phone → Self) | Android → Android | P1 | `MobileSelfBackend` (`app_process` uid 2000 / Accessibility contract) | contract ready / awaiting hardware | unverified |
| 5 | C2 | C (Phone → Self) | iOS → iOS | P2 | `MobileSelfBackend` (iOS sandbox boundary — fail-closed) | fail-closed by design | unverified |
| 6 | C3 | C (Phone → Self) | HarmonyOS → HarmonyOS | P2 | `MobileSelfBackend` (`uitest` / Accessibility contract — fail-closed) | contract ready / awaiting hardware | unverified |

## Cross-Device Links (36 / 42 — Ordered 6×6 Matrix)

| # | Link ID | Direction | Controller → Target | Priority | Transport / Backend | Code & CI Status | Real Hardware Verified |
|---|---|---|---|---|---|---|---|
| 7 | B1 | B (Desktop → Phone) | macOS → Android | **P0** | `AndroidBackend` (Apache-2.0 `scrcpy-server 5.0.1` + `adb`) | code+CI ready (`macos-latest`) / awaiting hardware | unverified |
| 8 | B2 | B (Desktop → Phone) | macOS → iOS | **P0** | `IosBackend` (CoreMediaIO + VideoToolbox H.264 USB mirror + MIT Apple XCUITest runner over `/var/run/usbmuxd`) | code+CI verified (`macos-latest`) | verified ([evidence/b2-mac-iphone-2026-12-10.md](../evidence/b2-mac-iphone-2026-12-10.md)) |
| 9 | B3 | B (Desktop → Phone) | macOS → HarmonyOS | P1 | `HarmonyOsBackend` (`hdc` + `uitest` / `snapshot_display`) | code+CI ready / awaiting hardware | unverified |
| 10 | B4 | B (Desktop → Phone) | Windows → Android | **P0** | `AndroidBackend` (Apache-2.0 `scrcpy-server 5.0.1` + Windows `adb.exe` / `%LOCALAPPDATA%\Android\Sdk`) | code+CI ready (`windows-latest`) / awaiting hardware | unverified |
| 11 | B5 | B (Desktop → Phone) | Linux → Android | **P0** | `AndroidBackend` (Apache-2.0 `scrcpy-server 5.0.1` + Linux `adb`) | code+CI ready (`ubuntu-latest`) / awaiting hardware | unverified |
| 12 | B6 | B (Desktop → Phone) | Windows → iOS | P2 | `IosBackend` (Windows AMDS `127.0.0.1:27015` TCP `usbmuxd` + XCUITest runner; strictly fail-closed when AMDS/runner absent) / `RemotePeerBackend` | code+CI ready (`windows-latest`) / awaiting hardware | unverified |
| 13 | B7 | B (Desktop → Phone) | Windows → HarmonyOS | P1 | `HarmonyOsBackend` (`hdc`) | code+CI ready / awaiting hardware | unverified |
| 14 | B8 | B (Desktop → Phone) | Linux → iOS | P2 | `IosBackend` (fail-closed on Linux) / `RemotePeerBackend` | fail-closed on Linux | unverified |
| 15 | B9 | B (Desktop → Phone) | Linux → HarmonyOS | P1 | `HarmonyOsBackend` (`hdc`) | code+CI ready / awaiting hardware | unverified |
| 16 | D1 | D (Desktop ↔ Desktop) | macOS → Windows | P1 | `RemotePeerBackend` → remote `WindowsDesktopBackend` | code+CI ready (3-OS CI) / awaiting hardware | unverified |
| 17 | D2 | D (Desktop ↔ Desktop) | macOS → Linux | P1 | `RemotePeerBackend` → remote `LinuxDesktopBackend` | code+CI ready (3-OS CI) / awaiting hardware | unverified |
| 18 | D3 | D (Desktop ↔ Desktop) | macOS → macOS (remote) | P1 | `RemotePeerBackend` → remote `MacosDesktopBackend` | code+CI ready (`macos-latest`) / awaiting hardware | unverified |
| 19 | D4 | D (Desktop ↔ Desktop) | Windows → macOS | P1 | `RemotePeerBackend` → remote `MacosDesktopBackend` | code+CI ready (3-OS CI) / awaiting hardware | unverified |
| 20 | D5 | D (Desktop ↔ Desktop) | Windows → Linux | P1 | `RemotePeerBackend` → remote `LinuxDesktopBackend` | code+CI ready (3-OS CI) / awaiting hardware | unverified |
| 21 | D6 | D (Desktop ↔ Desktop) | Windows → Windows (remote) | P1 | `RemotePeerBackend` → remote `WindowsDesktopBackend` | code+CI ready (`windows-latest`) / awaiting hardware | unverified |
| 22 | D7 | D (Desktop ↔ Desktop) | Linux → macOS | P1 | `RemotePeerBackend` → remote `MacosDesktopBackend` | code+CI ready (3-OS CI) / awaiting hardware | unverified |
| 23 | D8 | D (Desktop ↔ Desktop) | Linux → Windows | P1 | `RemotePeerBackend` → remote `WindowsDesktopBackend` | code+CI ready (3-OS CI) / awaiting hardware | unverified |
| 24 | D9 | D (Desktop ↔ Desktop) | Linux → Linux (remote) | P1 | `RemotePeerBackend` → remote `LinuxDesktopBackend` | code+CI ready (`ubuntu-latest`) / awaiting hardware | unverified |
| 25 | D10 | D (Phone → Desktop) | Android → macOS | P1 | `RemotePeerBackend` → remote `MacosDesktopBackend` | code+CI ready / awaiting hardware | unverified |
| 26 | D11 | D (Phone → Desktop) | Android → Windows | P1 | `RemotePeerBackend` → remote `WindowsDesktopBackend` | code+CI ready / awaiting hardware | unverified |
| 27 | D12 | D (Phone → Desktop) | Android → Linux | P1 | `RemotePeerBackend` → remote `LinuxDesktopBackend` | code+CI ready / awaiting hardware | unverified |
| 28 | D13 | D (Phone → Desktop) | iOS → macOS | P1 | `RemotePeerBackend` → remote `MacosDesktopBackend` | code+CI ready / awaiting hardware | unverified |
| 29 | D14 | D (Phone → Desktop) | iOS → Windows | P1 | `RemotePeerBackend` → remote `WindowsDesktopBackend` | code+CI ready / awaiting hardware | unverified |
| 30 | D15 | D (Phone → Desktop) | iOS → Linux | P1 | `RemotePeerBackend` → remote `LinuxDesktopBackend` | code+CI ready / awaiting hardware | unverified |
| 31 | D16 | D (Phone → Desktop) | HarmonyOS → macOS | P1 | `RemotePeerBackend` → remote `MacosDesktopBackend` | code+CI ready / awaiting hardware | unverified |
| 32 | D17 | D (Phone → Desktop) | HarmonyOS → Windows | P1 | `RemotePeerBackend` → remote `WindowsDesktopBackend` | code+CI ready / awaiting hardware | unverified |
| 33 | D18 | D (Phone → Desktop) | HarmonyOS → Linux | P1 | `RemotePeerBackend` → remote `LinuxDesktopBackend` | code+CI ready / awaiting hardware | unverified |
| 34 | D19 | D (Phone ↔ Phone) | Android → Android (remote) | P2 | `RemotePeerBackend` → remote Android node | code+CI ready / awaiting hardware | unverified |
| 35 | D20 | D (Phone ↔ Phone) | Android → iOS | P2 | `RemotePeerBackend` → remote iOS node (fail-closed) | fail-closed on target | unverified |
| 36 | D21 | D (Phone ↔ Phone) | Android → HarmonyOS | P2 | `RemotePeerBackend` → remote HarmonyOS node | code+CI ready / awaiting hardware | unverified |
| 37 | D22 | D (Phone ↔ Phone) | iOS → Android | P2 | `RemotePeerBackend` → remote Android node | code+CI ready / awaiting hardware | unverified |
| 38 | D23 | D (Phone ↔ Phone) | iOS → iOS (remote) | P2 | `RemotePeerBackend` → remote iOS node (fail-closed) | fail-closed on target | unverified |
| 39 | D24 | D (Phone ↔ Phone) | iOS → HarmonyOS | P2 | `RemotePeerBackend` → remote HarmonyOS node | code+CI ready / awaiting hardware | unverified |
| 40 | D25 | D (Phone ↔ Phone) | HarmonyOS → Android | P2 | `RemotePeerBackend` → remote Android node | code+CI ready / awaiting hardware | unverified |
| 41 | D26 | D (Phone ↔ Phone) | HarmonyOS → iOS | P2 | `RemotePeerBackend` → remote iOS node (fail-closed) | fail-closed on target | unverified |
| 42 | D27 | D (Phone ↔ Phone) | HarmonyOS → HarmonyOS (remote) | P2 | `RemotePeerBackend` → remote HarmonyOS node | code+CI ready / awaiting hardware | unverified |

## Totals

- Local links: `1/6` hardware-verified (A1 verified; A2/A3 code+CI ready awaiting hardware; C1/C2/C3 unverified)
- Cross-device links: `1/36` hardware-verified (P0 B1/B2/B4/B5: `1/4` — B2 verified; B1/B4/B5 code+CI ready awaiting hardware)
- **Grand total: `2/42` real-hardware verified**
