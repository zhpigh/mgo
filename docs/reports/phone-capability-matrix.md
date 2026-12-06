# Phase 1 phone capability matrix

Date: 2026-12-06
Task: `task_5339907605ed` (item 119 follow-up)
Source branch: `zhpigh/phase1-phone-api-bridge` (item 119 documentation follow-up)
Landed branch: `zhpigh/phase1-integrated-all`
Worktree: `~/orca/workspaces/mgo/phase1-integrate`
Required baseline tree: `e526ac3a227ac710c47093f28547139b37b05a07`

The platform citations below were re-checked against the landed tree. Android
`transport.rs` line ranges were recomputed after rustfmt; they are the landed
line numbers, not the pre-rustfmt source line numbers.

Companion to `docs/reports/phone-harness-exposure-2026-12-06.md`.

## How to read this matrix

Status values describe what the **compiled** platform code supports. They are
**not** measurements taken by this task.

| Status | Meaning |
|---|---|
| `implemented` | The capability is implemented against the platform's public interface, but no hardware validation was performed. |
| `implemented (mock)` | Implemented against a deterministic mock backend only. |
| `mock only, not real-device verified` | Implemented against a mock lifecycle; no real-device path exists. |
| `not real-device verified` | Implemented against public platform behavior; no hardware validation performed. |
| `blocked` | The compiled code fails closed for this capability: the platform boundary forbids it, or the operation returns `Unsupported`. |
| `platform blocked` | No public platform API permits the capability from a host daemon. |
| `not implemented in the compiled crate` | The compiled crate exposes no operation for this capability at all. |

**No device, emulator, or simulator was contacted for this matrix.** No row
below is backed by a runtime observation; every row is read from the compiled
source at the cited line, and the "Live source" column is the only evidence
offered.

**Citation rule.** Every citation points into a file declared by that crate's
`lib.rs`; Android's `adb.rs`, `mock.rs`, `human.rs` and `journal.rs`, iOS's
`journal.rs`, and HarmonyOS's `idempotency.rs`, `observation.rs` and `wp1.rs`
are inactive reference material that no `mod` declaration reaches, are not
compiled, and are therefore not cited anywhere in this matrix. In the tables,
`android/`, `ios/`, and `harmonyos/` abbreviate
`crates/mgo-backend-<platform>/src/`; every backend citation uses that
crate-qualified prefix.

"Compiled" here means "reachable from the crate's module declarations in
`lib.rs`". No Cargo invocation was permitted for this task, so this was
verified by reading each `lib.rs`, not by running a compiler.

## Android — compiled crate

Declared modules (`crates/mgo-backend-android/src/lib.rs`): `device`
(`crates/mgo-backend-android/src/lib.rs:8`), `error`
(`crates/mgo-backend-android/src/lib.rs:9`), `mock_transport`
(`crates/mgo-backend-android/src/lib.rs:10`), `transport`
(`crates/mgo-backend-android/src/lib.rs:11`). The imported
high-level backend, human-grant registry, request journal, and full mock
adapter are explicitly inactive reference material
(`crates/mgo-backend-android/src/lib.rs:3-6`).

The compiled crate declares **no** `AndroidAdapter::capability_matrix()`
implementation — `capability_matrix` exists only as a trait method
(`crates/mgo-backend-android/src/device.rs:184`). The Android rows below are
therefore read from the live transport implementations and from the trait
defaults that fail closed with `Err(AndroidError::Unsupported)`
(`crates/mgo-backend-android/src/device.rs:230-240`).

### Android — ADB transport (live)

Source: `crates/mgo-backend-android/src/transport.rs` (declared at
`crates/mgo-backend-android/src/lib.rs:11`); traits and defaults at
`crates/mgo-backend-android/src/device.rs` (declared at
`crates/mgo-backend-android/src/lib.rs:8`).

| Capability | Status | Gating limitation / reason | Live source |
|---|---|---|---|
| `discovery` | not real-device verified | Implemented against public ADB behavior (`adb devices -l`); no hardware validation performed. | `android/transport.rs:132-178` |
| `video_observation` | not real-device verified | `adb exec-out screencap -p` over public ADB behavior; no hardware validation performed. | `android/transport.rs:235-258` |
| `ui_tree` | not real-device verified | `adb exec-out uiautomator dump /dev/tty`; no hardware validation performed. | `android/transport.rs:260-280` |
| `touch` | not real-device verified | `adb shell input tap`; no hardware validation performed. | `android/transport.rs:291` |
| `key_input` | not real-device verified | `adb shell input keyevent`, key name validated; no hardware validation performed. | `android/transport.rs:299-304` |
| `text_input` | not real-device verified | `adb shell input text`, length-bounded to 65 536 bytes; no hardware validation performed. | `android/transport.rs:293-298` |
| `power_control` | **blocked** | The live ADB transport does not override the trait default, so the operation fails closed with `AndroidError::Unsupported`. | `android/device.rs:236-238`, `android/transport.rs:127-325` |
| `window_control` | **blocked** | Same: the trait default fails closed with `AndroidError::Unsupported`. | `android/device.rs:239-241`, `android/transport.rs:127-325` |
| `clipboard_read` | **blocked** | Same: the trait default fails closed with `AndroidError::Unsupported`. | `android/device.rs:230-232`, `android/transport.rs:127-325` |
| `clipboard_write` | **blocked** | Same: the trait default fails closed with `AndroidError::Unsupported`. | `android/device.rs:233-235`, `android/transport.rs:127-325` |
| `human_takeover` | **not implemented in the compiled crate** | Neither live trait exposes a human-takeover operation and the live ADB transport implements none; human grants are daemon-owned, and the imported human-grant registry is inactive reference material. | `android/device.rs:183-243`, `android/transport.rs:127-325`, `android/lib.rs:3-6` |

### Android — deterministic mock transport (live)

Source: `crates/mgo-backend-android/src/mock_transport.rs` (declared at
`crates/mgo-backend-android/src/lib.rs:10`).

| Capability | Status | Gating limitation / reason | Live source |
|---|---|---|---|
| `discovery` | implemented (mock) | Deterministic mock transport; not real-device verified. | `android/mock_transport.rs:122-130` |
| `video_observation` | implemented (mock) | Deterministic 1×1 PNG frame; not real-device verified. | `android/mock_transport.rs:154-166` |
| `ui_tree` | implemented (mock) | Deterministic single-node tree; not real-device verified. | `android/mock_transport.rs:168-186` |
| `touch` | implemented (mock) | Deterministic device-input recording; not real-device verified. | `android/mock_transport.rs:188-192` |
| `key_input` | implemented (mock) | Same deterministic device-input path; not real-device verified. | `android/mock_transport.rs:188-192` |
| `text_input` | implemented (mock) | Same deterministic device-input path; not real-device verified. | `android/mock_transport.rs:188-192` |
| `clipboard_read` | implemented (mock) | In-memory mock clipboard; not real-device verified. | `android/mock_transport.rs:194-198` |
| `clipboard_write` | implemented (mock) | In-memory mock clipboard, length-bounded to 65 536 bytes; not real-device verified. | `android/mock_transport.rs:200-208` |
| `power_control` | implemented (mock) | Recorded, deterministic mock power command; not real-device verified. | `android/mock_transport.rs:210-217` |
| `window_control` | implemented (mock) | Recorded, deterministic mock window command; not real-device verified. | `android/mock_transport.rs:219-226` |
| `human_takeover` | **not implemented in the compiled crate** | The live mock transport implements no human-takeover operation; human grants are daemon-owned, and the imported human-grant registry is inactive reference material. | `android/mock_transport.rs:117-232`, `android/lib.rs:3-6` |

Note: the mock rows are the only rows whose status is `implemented`, and they
are implemented against a deterministic mock, not a device. They do not make the
ADB transport real-device capable.

## iOS — public platform boundary (live)

Source: `crates/mgo-backend-ios/src/public_boundary.rs:23-39` (declared at
`crates/mgo-backend-ios/src/lib.rs:11`).
Capability enum: `crates/mgo-backend-ios/src/model.rs:62-74` (declared at
`crates/mgo-backend-ios/src/lib.rs:10`).
Every row is `platform_blocked`; the adapter returns `IosError::Unsupported`
for discovery and pairing
(`crates/mgo-backend-ios/src/public_boundary.rs:41-48`).

| Capability | Status | Official-API limitation that gates it | Live source |
|---|---|---|---|
| `discovery` | **platform blocked** | `DeviceDiscoveryUI` is user-mediated discovery/pairing, not arbitrary system-wide control. | `ios/public_boundary.rs:25` |
| `trusted_local_pairing` | **platform blocked** | No production host-to-iPhone control transport or credential provider is implemented. | `ios/public_boundary.rs:26` |
| `screen_observation` | **platform blocked** | Public capture APIs require an eligible app context and user-mediated capture; arbitrary host capture is unavailable. | `ios/public_boundary.rs:27` |
| `ui_tree` | **platform blocked** | `UIAccessibility` exposes the calling app's interface, not arbitrary cross-app UI. | `ios/public_boundary.rs:28` |
| `touch_input` | **platform blocked** | No public API injects touch into arbitrary iPhone apps from a host daemon. | `ios/public_boundary.rs:29` |
| `key_input` | **platform blocked** | No public API injects keys into arbitrary iPhone apps from a host daemon. | `ios/public_boundary.rs:30` |
| `text_input` | **platform blocked** | No public API injects text into arbitrary iPhone apps from a host daemon. | `ios/public_boundary.rs:31` |
| `clipboard_read` | **platform blocked** | No general-purpose host API reads the iPhone system clipboard. | `ios/public_boundary.rs:32` |
| `clipboard_write` | **platform blocked** | No general-purpose host API writes the iPhone system clipboard. | `ios/public_boundary.rs:33` |
| `human_takeover` | **platform blocked** | Device-side human takeover signaling is not implemented for a real transport. | `ios/public_boundary.rs:34` |

## iOS — deterministic mock adapter (live)

Source: `crates/mgo-backend-ios/src/mock.rs:181-197` (declared at
`crates/mgo-backend-ios/src/lib.rs:9`). Each record is
`CapabilityRecord::mock` — `CapabilityState::Implemented` with
`VerificationState::MockOnly` and evidence `L1 deterministic mock only`
(`crates/mgo-backend-ios/src/model.rs:109-119`).

| Capability | Status | Gating limitation / reason | Live source |
|---|---|---|---|
| `discovery` | implemented (mock) | Mock contract implementation; not real-device or real-transport evidence. | `ios/mock.rs:183` |
| `trusted_local_pairing` | implemented (mock) | Mock contract implementation; not real-device or real-transport evidence. | `ios/mock.rs:184` |
| `screen_observation` | implemented (mock) | Mock contract implementation; not real-device or real-transport evidence. | `ios/mock.rs:185` |
| `ui_tree` | implemented (mock) | Mock contract implementation; not real-device or real-transport evidence. | `ios/mock.rs:186` |
| `touch_input` | implemented (mock) | Mock contract implementation; not real-device or real-transport evidence. | `ios/mock.rs:187` |
| `key_input` | implemented (mock) | Mock contract implementation; not real-device or real-transport evidence. | `ios/mock.rs:188` |
| `text_input` | implemented (mock) | Mock contract implementation; not real-device or real-transport evidence. | `ios/mock.rs:189` |
| `clipboard_read` | implemented (mock) | Mock contract implementation; not real-device or real-transport evidence. | `ios/mock.rs:190` |
| `clipboard_write` | implemented (mock) | Mock contract implementation; not real-device or real-transport evidence. | `ios/mock.rs:191` |
| `human_takeover` | implemented (mock) | Mock contract implementation; not real-device or real-transport evidence. | `ios/mock.rs:192` |

This mock adapter does not weaken the public-boundary rows above: it is a
deterministic contract, not a real-device or real-transport path.

## HarmonyOS

Source: `crates/mgo-backend-harmonyos/src/lib.rs` (capability matrix) and
`crates/mgo-backend-harmonyos/src/hdc.rs` (real transport). The live surface is
the real `HdcTransport` over documented `hdc` commands plus
`MockHarmonyTransport`; `idempotency.rs`, `observation.rs` and `wp1.rs` remain
inactive reference material.

No HarmonyOS host was connected while the transport was written. Every row is
**not real-device verified**; the implemented rows are compile-proved and
exercised by deterministic fake-connector tests only. The observation is
recorded in `evidence/phase1-harmonyos-hdc-transport-2026-12-06.md`.

| Capability | Status | Gating limitation / reason | Live source |
|---|---|---|---|
| `discovery` | implemented transport, not real-device verified | Parses the documented `hdc list targets -v` device/state list. | `harmonyos/src/hdc.rs` |
| `trusted_pairing` | **platform blocked** | hdc device authorization is a user-side USB-debugging handshake; the transport only reads the documented authorization state and never requests, grants, or modifies a device permission. | `harmonyos/src/hdc.rs` |
| `accessibility_tree` | **platform blocked** | The UI-tree path is not implemented in this transport; uitest is a separate device-side test tool with its own HAP/permission boundary. | `harmonyos/src/hdc.rs` |
| `clipboard` | **platform blocked** | Clipboard access is not part of `HarmonyTransport` and must not be emulated through the input path. | `harmonyos/src/hdc.rs` |
| `screen_observation` | implemented transport, not real-device verified | Documented `snapshot_display -f` plus bounded `file recv`; the temporary capture is private and removed immediately. | `harmonyos/src/hdc.rs` |
| `touch_input` | implemented transport, not real-device verified | Documented `uinput -T -d/-u` tap and `uinput -T -m` swipe. | `harmonyos/src/hdc.rs` |
| `key_input` | implemented transport, not real-device verified | Documented numeric OpenHarmony key codes through `uinput -K -d/-u`. | `harmonyos/src/hdc.rs` |
| `text_input` | implemented transport, not real-device verified | Documented `uinput -K -t`, shell-quoted and size-bounded. | `harmonyos/src/hdc.rs` |
| `human_takeover` | **platform blocked** | No documented device-side primitive cancels input already accepted by `uinput`; `cancel_and_confirm` refuses with `BackendUnavailable` instead of claiming a cancellation. | `harmonyos/src/hdc.rs` |

## Which Phase 1 surface capability touches which platform capability

The Phase 1 surface exposes the daemon's phone API, not a platform driver. The
platform rows above determine what the daemon can actually do once it is
reachable; the surface itself adds no platform authority.

| Phase 1 tool / CLI command | Platform capabilities it can reach | Real-device status today |
|---|---|---|
| `mgo_phase1_discover` / `mgo phase1 discover` | `discovery` | Android ADB: implemented, not verified. iOS: platform blocked (mock only). HarmonyOS: implemented transport, not verified. |
| `mgo_phase1_observe_ui_tree` / `mgo phase1 observe-ui-tree` | `ui_tree` / `accessibility_tree` | Android ADB: implemented, not verified. iOS: platform blocked (mock only). HarmonyOS: accessibility tree platform blocked. |
| `mgo_phase1_session` / `mgo phase1 session` | session/target state owned by the daemon | No platform capability of its own. |
| `mgo_phase1_submit_ai` / `mgo phase1 submit-ai` | `touch`, `key_input`, `text_input`, `ui_tree` | Android ADB: implemented, not verified. iOS: platform blocked (mock only). HarmonyOS: implemented transport, not verified. |
| `mgo_phase1_dispatch_next` / `mgo phase1 dispatch-next` | the admitted operation | No platform capability of its own. |
| `mgo_phase1_human_takeover` / `mgo phase1 human-takeover` | `human_takeover` | Android: not implemented in the compiled platform crate; the human grant is daemon-owned. iOS: platform blocked (mock only). HarmonyOS: transport refuses cancellation; platform blocked. |
| `mgo_phase1_submit_human` / `mgo phase1 submit-human` | `touch`, `key_input`, `text_input` | Same as the AI action row. |
| `mgo_phase1_emergency_fence` / `mgo phase1 emergency-fence` | authority transition only | No platform capability of its own. |
| `mgo_phase1_claim_open` / `mgo phase1 claim-open` | claim/session authority | No platform capability of its own. |
| `mgo_phase1_release_human_grant` / `mgo phase1 release-human-grant` | grant authority | No platform capability of its own. |
| `mgo_phase1_recover` / `mgo phase1 recover` | runtime recovery | No platform capability of its own. |
| `mgo_phase1_audit_summary` / `mgo phase1 audit-summary` | audit read | No platform capability of its own. |
| `mgo_phase1_negotiate` / `mgo phase1 negotiate` | version negotiation | No platform capability of its own. |
| `mgo_phase1_capabilities` / `mgo phase1 capabilities` | reports this matrix's source rows | No I/O at all. |

## Summary counts

- Rows that are **blocked** or **platform blocked**: 4 (Android ADB: clipboard
  read, clipboard write, power control, window control) + 10 (iOS public
  boundary) + 4 (HarmonyOS) = **18**.
- Rows that are **not real-device verified** (live public-platform code): 6
  (Android ADB).
- Rows that are **mock only**: 10 (Android mock transport) + 10 (iOS mock
  adapter) + 5 (HarmonyOS) = **25**.
- Rows that are **not implemented in the compiled crate**: 2 (Android human
  takeover, in the ADB and mock rows).
- Rows backed by a real-device measurement: **0**.

## Evidence that does not exist for this matrix

- No device, emulator, or simulator was connected or enumerated.
- No capability was executed, so no row was confirmed at runtime.
- No screenshot, video capture, UI-tree dump, or input injection was produced
  by this task.
- No Android, iOS, or HarmonyOS build was compiled (no Cargo invocation was
  permitted); "compiled" here means reachable from the crate's `lib.rs`
  module declarations, verified by reading those declarations.
- The reason and evidence strings quoted in this matrix are copied from the
  compiled source declarations; they are not observations.
- The Android rows are not read from a capability-matrix implementation,
  because the compiled Android crate declares none; they are read from the
  live transport implementations and from the trait defaults that return
  `Err(AndroidError::Unsupported)`.

## Frozen-contract check for this report

```
$ git -C ~/orca/workspaces/mgo/phase1-integrate diff --name-only e526ac3a227ac710c47093f28547139b37b05a07 -- crates/mgo-core crates/mgo-protocol
<no output>
```

`crates/mgo-core` and `crates/mgo-protocol` are byte-identical to the required
baseline tree, and no file was added or removed under either directory.
