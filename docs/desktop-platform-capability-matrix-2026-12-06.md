# Desktop platform capability matrix

Date: 2026-12-06  
Workspace: `~/orca/workspaces/mgo/phase1-integration-frozen-wp1`  
Scope: item 116 — macOS, Windows and Linux backends bound to the shared item
109 target-general desktop authority runtime.

This document is **source evidence only**. No build, test, binary, runtime,
native API, GUI session or real device was run. The source landing ran
`cargo fmt --all` and `cargo fmt --all -- --check`, and the landed tree is
rustfmt-clean; no `cargo build`, `cargo check`, `cargo test` or `cargo clippy`
was run. The regression names below are authored tests, not passing-test
evidence. The authoritative native surface in this tree is a fail-closed
scaffold: it contains no native platform call and never simulates a permission
grant.

> **Landing note (item 122, 2026-12-06).** This document was authored in the
> item 116 workspace named above and was landed on
> `zhpigh/phase1-desktop-platform` in
> `ef3c8fcd10a56edde659c43f9d9417c1f1191c43`, followed by this
> documentation-only reference correction. Every file:line reference below
> points at the landed rustfmt-clean files. No capability, status or
> permission claim was changed.

## Status vocabulary

| Status | Exact meaning |
|---|---|
| `Implemented` | The deterministic mock I/O path and the corresponding adapter translation are implemented in source and a regression is authored. This is not evidence of native or device execution. |
| `Blocked` | The capability cannot be implemented honestly at the declared platform boundary. Both mock and native surfaces refuse it; no permission bypass, mirror-window route or typed-text emulation exists. |
| `NotRealDeviceVerified` | The capability is specified and permission-gated in source, but this tree contains no native implementation for it and no real-device evidence. It must not be reported as working on hardware. |

`Implemented but unverified on real hardware` below means only the deterministic
mock implementation exists. It is deliberately **not** called a native
implementation. Native status for every non-blocked capability is
`NotRealDeviceVerified`; native status for every blocked capability is `Blocked`.

The shared `DesktopInputAdapter` seam is defined at
`crates/mgo-daemon/src/desktop_runtime/model.rs:992-1013`. Each platform port owns
no `DeviceId`, claim, epoch, lease, idempotency key, audit record or peer identity
(see the three `port.rs` trait contracts at
`crates/mgo-backend-macos/src/port.rs:85-105`,
`crates/mgo-backend-windows/src/port.rs:93-113`, and
`crates/mgo-backend-linux/src/port.rs:87-107`).

## macOS

> **Update: Phase 1 macOS native transport (branch `zhpigh/phase1-macos-native-transport`).**
> The table below is the item-116 source-evidence snapshot and was accurate when
> it landed: at that time `native.rs` was a fail-closed scaffold. It has since
> been replaced by a real native port, so the historical `Native status` column
> and the line references below are superseded. Current native status:
>
> | Capability | Current native status | Recorded evidence |
> |---|---|---|
> | `app_discovery` | `NotRealDeviceVerified` | No native enumeration implemented. |
> | `window_discovery` | `NotRealDeviceVerified` | No native `CGWindowList` path. |
> | `screen_observation` | `NotRealDeviceVerified` | No native capture path. |
> | `ui_accessibility` | `NotRealDeviceVerified` | No native `AXUIElement` inspection. |
> | `pointer_input` | `VerifiedOnNamedHost` | Real `CGEvent` tap observed on a scratch AppKit surface the project owns; drag path compile-proved and deterministically tested, not independently observed. |
> | `keyboard_input` | `VerifiedOnNamedHost` | Real Return key press (keycode 36) observed on the same scratch surface; unknown names refused. |
> | `text_input` | `VerifiedOnNamedHost` | Unicode payload observed in the scratch text field; empty/oversized refused. |
> | `clipboard_read` | `Blocked` | Still always refused and never emulated through input. |
> | `human_takeover` | `NativeImplemented` | Native `cancel_and_confirm` releases a held button/key; deterministic regressions pass. Not behaviour-verified with a held input. |
> | `permission_probe` | `VerifiedOnNamedHost` | Read-only `AXIsProcessTrusted` / `IOHIDCheckAccess` / `CGPreflightScreenCaptureAccess` observed; never prompts. |
> | `display_geometry` | `VerifiedOnNamedHost` | Live `CGMainDisplayID` / `CGDisplayBounds` / pixel-size geometry observed. |
>
> "Named host" is the owner's macOS 15.8.1 / Darwin 24.6.0 / aarch64 Mac. This is
> host-scoped evidence, not recurring device CI, released support or a claim that
> arbitrary third-party applications are controlled reliably. Current truth:
> `docs/architecture.md`, `docs/product.md`, `docs/device-capabilities.md` and
> `evidence/phase1-macos-native-transport.md`.

Permission vocabulary and exact TCC service names:
`crates/mgo-backend-macos/src/capability.rs:15-48`.

| Capability | Mock status | Native status | Exact gating platform permission | Implemented but unverified on real hardware | What fails closed |
|---|---|---|---|---|---|
| `app_discovery` | `Implemented` | `NotRealDeviceVerified` | None; reachable only from a real login session | Mock enumeration fixture only; no native enumeration | Native scaffold refuses every operation (`native.rs:25-41`). |
| `window_discovery` | `Implemented` | `NotRealDeviceVerified` | Screen Recording — `kTCCServiceScreenCapture` | Mock window metadata only; no `CGWindowList` call | Missing/unknown Screen Recording fails before native event synthesis. |
| `screen_observation` | `Implemented` | `NotRealDeviceVerified` | Screen Recording — `kTCCServiceScreenCapture` | No native capture path | Missing/unknown Screen Recording fails closed. |
| `ui_accessibility` | `Implemented` | `NotRealDeviceVerified` | Accessibility — `kTCCServiceAccessibility` | No `AXUIElement` call | Missing/unknown Accessibility fails closed. |
| `pointer_input` | `Implemented` | `NotRealDeviceVerified` | Accessibility — `kTCCServiceAccessibility`; Input Monitoring — `kTCCServiceListenEvent` | Mock `Tap`/`Swipe` events only; no `CGEvent` call | Both permissions must be `Granted`; `NotDetermined` becomes `CapabilityUnavailable`, denial becomes `PermissionDenied` (`mock.rs:157-167,197-211`; `port.rs:45-77`). |
| `keyboard_input` | `Implemented` | `NotRealDeviceVerified` | Accessibility — `kTCCServiceAccessibility`; Input Monitoring — `kTCCServiceListenEvent` | Mock `Key` events only | Same gate as pointer input. |
| `text_input` | `Implemented` | `NotRealDeviceVerified` | Accessibility — `kTCCServiceAccessibility`; Input Monitoring — `kTCCServiceListenEvent` | Mock `Text` event only; content is dropped after the permission check (`mock.rs:222-224`) | Same gate as pointer input. |
| `clipboard_read` | `Blocked` | `Blocked` | Accessibility is named, but no clipboard path is implemented | None | Always refused; must not be emulated through input (`capability.rs:191-198`). |
| `human_takeover` | `Implemented` | `NotRealDeviceVerified` | None; authority-side fence plus adapter cancellation | Mock fence/cancellation only | Native cancellation scaffold refuses; no claim that an already-crossed event can be undone (`adapter.rs:185-196`). |
| `permission_probe` | `Implemented` | `NotRealDeviceVerified` | Screen Recording, Accessibility, Input Monitoring | Mock explicit states only | Native probe is absent; native scaffold reports `NotDetermined` (`native.rs:38-40`). |

Matrix rows: `crates/mgo-backend-macos/src/capability.rs:125-219`.  
Mock execution and permission gate: `crates/mgo-backend-macos/src/mock.rs:189-234`.  
Native fail-closed scaffold: `crates/mgo-backend-macos/src/native.rs:25-41`.  
Authored regressions: `crates/mgo-backend-macos/src/tests.rs:215-383`.

## Windows

Permission vocabulary and exact API families:
`crates/mgo-backend-windows/src/capability.rs:12-54`.

| Capability | Mock status | Native status | Exact gating platform permission | Implemented but unverified on real hardware | What fails closed |
|---|---|---|---|---|---|
| `window_discovery` | `Implemented` | `NotRealDeviceVerified` | None; limited to the current interactive desktop | Mock metadata only; no `EnumWindows` call | Native scaffold refuses every operation (`native.rs:25-41`). |
| `screen_observation` | `Implemented` | `NotRealDeviceVerified` | Windows Graphics Capture — user-mediated capture agreement | No native capture path | Missing/unknown capture gate fails closed. |
| `ui_automation` | `Implemented` | `NotRealDeviceVerified` | UI Automation (UIA) client access; integrity level also bounds cross-process access | No UIA call | Missing/unknown UIA or integrity access fails closed. |
| `pointer_input` | `Implemented` | `NotRealDeviceVerified` | Input injection — `SendInput`; integrity level — UIPI/UAC | Mock `Click`/`Drag` only | Both gates must be `Granted`; a lower-integrity process never drives a higher-integrity target (`capability.rs:151-161`). |
| `keyboard_text_input` | `Implemented` | `NotRealDeviceVerified` | Input injection — `SendInput`; integrity level — UIPI/UAC | Mock `Key`/`Text` only | Same gate as pointer input. |
| `elevated_or_secure_desktop_input` | `Blocked` | `Blocked` | Integrity level — UIPI/UAC; secure desktop is unreachable for every process | None | `secure_desktop` returns `IntegrityLevelBlocked` → `PermissionDenied`; the backend never elevates (`mock.rs:212-216`; `port.rs:42-46,72-85`). |
| `clipboard` | `Blocked` | `Blocked` | None implemented | None | Always refused; must not be emulated through typed input (`capability.rs:181-188`). |
| `human_takeover` | `Implemented` | `NotRealDeviceVerified` | None; authority-side fence plus adapter cancellation | Mock fence/cancellation only | Native cancellation scaffold refuses. |
| `permission_probe` | `Implemented` | `NotRealDeviceVerified` | Windows Graphics Capture, UIA, SendInput, integrity level | Mock explicit states only | Native probe is absent; native scaffold reports `NotDetermined` (`native.rs:38-40`). |

Matrix rows: `crates/mgo-backend-windows/src/capability.rs:126-210`.  
Mock execution and permission/integrity gate:
`crates/mgo-backend-windows/src/mock.rs:204-254`.  
Native fail-closed scaffold: `crates/mgo-backend-windows/src/native.rs:25-41`.  
Authored regressions: `crates/mgo-backend-windows/src/tests.rs:217-405`.

## Linux

Linux has two incompatible display-server worlds. Wayland has no general input
injection protocol and no global window list; X11 input injection is bounded by
the X11 authorization cookie. The display-server distinction is encoded at
`crates/mgo-backend-linux/src/capability.rs:21-41` and enforced in the mock at
`crates/mgo-backend-linux/src/mock.rs:229-234`.

Permission vocabulary and exact API families:
`crates/mgo-backend-linux/src/capability.rs:51-97`.

| Capability | Display servers | Mock status | Native status | Exact gating platform permission | Implemented but unverified on real hardware | What fails closed |
|---|---|---|---|---|---|---|
| `app_window_discovery` | X11 only | `Implemented` | `NotRealDeviceVerified` | X11 authorization — `XAUTHORITY` / MIT-MAGIC-COOKIE-1 | Mock window metadata only; no X11 call | Wayland has no global window list; no route exists (`capability.rs:171-180`). |
| `screen_observation` | Wayland, X11 | `Implemented` | `NotRealDeviceVerified` | XDG Desktop Portal session; PipeWire screen capture via the portal | No portal/PipeWire call | Missing/unknown portal or capture gate fails closed. |
| `accessibility_tree` | Wayland, X11 | `Implemented` | `NotRealDeviceVerified` | AT-SPI2 accessibility bus | No AT-SPI call | Missing/unknown AT-SPI access fails closed. |
| `pointer_input` | X11 only | `Implemented` | `NotRealDeviceVerified` | X11 authorization; X11 input injection — XTest | Mock `Tap`/`Swipe` only | Wayland always returns `PlatformBlocked` before any event (`mock.rs:229-234`); X11 requires both grants. |
| `keyboard_text_input` | X11 only | `Implemented` | `NotRealDeviceVerified` | X11 authorization; X11 input injection — XTest | Mock `Key`/`Text` only | Same X11-only gate as pointer input. |
| `wayland_input_injection` | Wayland | `Blocked` | `Blocked` | No sanctioned general input-injection protocol exists | None | Always `PlatformBlocked` → `UnsupportedCapability`; never routes through a mirror window or private extension (`capability.rs:226-234`; `mock.rs:229-234`). |
| `clipboard` | Wayland, X11 | `Blocked` | `Blocked` | None implemented | None | Always refused; must not be emulated through typed input (`capability.rs:235-243`). |
| `human_takeover` | Wayland, X11 | `Implemented` | `NotRealDeviceVerified` | None; authority-side fence plus adapter cancellation | Mock fence/cancellation only | Native cancellation scaffold refuses. |
| `permission_probe` | Wayland, X11 | `Implemented` | `NotRealDeviceVerified` | Portal session, PipeWire capture, AT-SPI, X11 authorization, XTest | Mock explicit states only | Native probe is absent; native scaffold reports `NotDetermined` (`native.rs:38-40`). |

Matrix rows: `crates/mgo-backend-linux/src/capability.rs:171-268`.  
Mock execution and display-server/permission gate:
`crates/mgo-backend-linux/src/mock.rs:221-272`.  
Native fail-closed scaffold: `crates/mgo-backend-linux/src/native.rs:25-41`.  
Authored regressions: `crates/mgo-backend-linux/src/tests.rs:218-417`.

## Cross-platform fail-closed rule

All three adapters use the same result discipline. A known pre-dispatch
rejection is committed as `NotAccepted` + `Failed` / `FailedNoEffect` +
`was_dispatched == False`. An ambiguous transport failure is returned to the
shared runtime as `ErrorCode::OutcomeUnknown`, so the runtime can enter
`BackendUncertain` rather than assert a no-effect outcome. See the identical
adapter dispatch implementations at
`crates/mgo-backend-macos/src/adapter.rs:151-182`,
`crates/mgo-backend-windows/src/adapter.rs:151-182`, and
`crates/mgo-backend-linux/src/adapter.rs:151-182`.
