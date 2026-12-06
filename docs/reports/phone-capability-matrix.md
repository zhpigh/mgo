# Phase 1 phone capability matrix

Date: 2026-12-06
Task: `task_820160341d4b` / item 119
Branch: `zhpigh/phase1-phone-api-bridge`
Worktree: `~/orca/workspaces/mgo/phase1-phone-api-bridge`
Required baseline tree: `e526ac3a227ac710c47093f28547139b37b05a07`

Companion to `docs/reports/phone-harness-exposure-2026-12-06.md`.

## How to read this matrix

Status values are exactly the ones the source declares; they are **not**
measurements taken by this task.

| Status | Meaning |
|---|---|
| `implemented` | The capability is implemented against the platform's public interface, but no hardware validation was performed. |
| `implemented (mock)` | Implemented against a deterministic mock backend only. |
| `mock only, not real-device verified` | Implemented against a mock lifecycle; no real-device path exists. |
| `not real-device verified` | Implemented against public platform behavior; no hardware validation performed. |
| `blocked` | The platform boundary forbids it; the surface fails closed. |
| `platform blocked` | No public platform API permits the capability from a host daemon. |

**No device, emulator, or simulator was contacted for this matrix.** No row
below is backed by a runtime observation; every row is the source declaration
at the cited line, and the "evidence" column reproduces the evidence string
declared in the source.

## Android — ADB transport

Source: `crates/mgo-backend-android/src/adb.rs:98`-`:131`.
Capability enum: `crates/mgo-backend-android/src/device.rs:14`-`:26`.
Evidence string for all ADB rows: `public-adb-behavior`.

| Capability | Status | Gating limitation / reason | Source |
|---|---|---|---|
| `discovery` | not real-device verified | Implemented against public ADB behavior; no hardware validation performed. | `crates/mgo-backend-android/src/adb.rs:100`-`:116` |
| `video_observation` | not real-device verified | Same public-ADB basis; no hardware validation performed. | `crates/mgo-backend-android/src/adb.rs:100`-`:116` |
| `ui_tree` | not real-device verified | Same public-ADB basis; no hardware validation performed. | `crates/mgo-backend-android/src/adb.rs:100`-`:116` |
| `touch` | not real-device verified | Same public-ADB basis; no hardware validation performed. | `crates/mgo-backend-android/src/adb.rs:100`-`:116` |
| `key_input` | not real-device verified | Same public-ADB basis; no hardware validation performed. | `crates/mgo-backend-android/src/adb.rs:100`-`:116` |
| `text_input` | not real-device verified | Same public-ADB basis; no hardware validation performed. | `crates/mgo-backend-android/src/adb.rs:100`-`:116` |
| `power_control` | not real-device verified | Same public-ADB basis; no hardware validation performed. | `crates/mgo-backend-android/src/adb.rs:100`-`:116` |
| `window_control` | not real-device verified | Same public-ADB basis; no hardware validation performed. | `crates/mgo-backend-android/src/adb.rs:100`-`:116` |
| `human_takeover` | not real-device verified | Same public-ADB basis; no hardware validation performed. | `crates/mgo-backend-android/src/adb.rs:100`-`:116` |
| `clipboard_read` | **blocked** | Shell clipboard access is version/permission dependent; fails closed. Evidence `android-clipboard-restrictions`. | `crates/mgo-backend-android/src/adb.rs:118`-`:123` |
| `clipboard_write` | **blocked** | Shell clipboard access is version/permission dependent; fails closed. Evidence `android-clipboard-restrictions`. | `crates/mgo-backend-android/src/adb.rs:124`-`:129` |

## Android — deterministic mock backend

Source: `crates/mgo-backend-android/src/mock.rs:321`-`:344`.
Evidence string for all rows: `deterministic-mock`.

| Capability | Status | Gating limitation / reason | Source |
|---|---|---|---|
| `discovery` | implemented (mock) | Implemented and deterministic; not real-device verified. | `crates/mgo-backend-android/src/mock.rs:323`-`:342` |
| `video_observation` | implemented (mock) | Implemented and deterministic; not real-device verified. | `crates/mgo-backend-android/src/mock.rs:323`-`:342` |
| `ui_tree` | implemented (mock) | Implemented and deterministic; not real-device verified. | `crates/mgo-backend-android/src/mock.rs:323`-`:342` |
| `touch` | implemented (mock) | Implemented and deterministic; not real-device verified. | `crates/mgo-backend-android/src/mock.rs:323`-`:342` |
| `key_input` | implemented (mock) | Implemented and deterministic; not real-device verified. | `crates/mgo-backend-android/src/mock.rs:323`-`:342` |
| `text_input` | implemented (mock) | Implemented and deterministic; not real-device verified. | `crates/mgo-backend-android/src/mock.rs:323`-`:342` |
| `clipboard_read` | implemented (mock) | Implemented and deterministic; not real-device verified. | `crates/mgo-backend-android/src/mock.rs:323`-`:342` |
| `clipboard_write` | implemented (mock) | Implemented and deterministic; not real-device verified. | `crates/mgo-backend-android/src/mock.rs:323`-`:342` |
| `power_control` | implemented (mock) | Implemented and deterministic; not real-device verified. | `crates/mgo-backend-android/src/mock.rs:323`-`:342` |
| `window_control` | implemented (mock) | Implemented and deterministic; not real-device verified. | `crates/mgo-backend-android/src/mock.rs:323`-`:342` |
| `human_takeover` | implemented (mock) | Implemented and deterministic; not real-device verified. | `crates/mgo-backend-android/src/mock.rs:323`-`:342` |

Note: the mock rows are the **only** rows in this matrix whose status is
`implemented`, and they are implemented against a deterministic mock, not a
device. They do not make the ADB transport real-device capable.

## iOS — public platform boundary

Source: `crates/mgo-backend-ios/src/public_boundary.rs:23`-`:39`.
Capability enum: `crates/mgo-backend-ios/src/model.rs:63`-`:74`.
Every row is `platform_blocked`; the adapter returns `IosError::Unsupported`
for discovery and pairing (`crates/mgo-backend-ios/src/public_boundary.rs:41`).

| Capability | Status | Official-API limitation that gates it | Source |
|---|---|---|---|
| `discovery` | **platform blocked** | `DeviceDiscoveryUI` is user-mediated discovery/pairing, not arbitrary system-wide control. | `crates/mgo-backend-ios/src/public_boundary.rs:24` |
| `trusted_local_pairing` | **platform blocked** | No production host-to-iPhone control transport or credential provider is implemented. | `crates/mgo-backend-ios/src/public_boundary.rs:25` |
| `screen_observation` | **platform blocked** | Public capture APIs require an eligible app context and user-mediated capture; arbitrary host capture is unavailable. | `crates/mgo-backend-ios/src/public_boundary.rs:26` |
| `ui_tree` | **platform blocked** | `UIAccessibility` exposes the calling app's interface, not arbitrary cross-app UI. | `crates/mgo-backend-ios/src/public_boundary.rs:27` |
| `touch_input` | **platform blocked** | No public API injects touch into arbitrary iPhone apps from a host daemon. | `crates/mgo-backend-ios/src/public_boundary.rs:28` |
| `key_input` | **platform blocked** | No public API injects keys into arbitrary iPhone apps from a host daemon. | `crates/mgo-backend-ios/src/public_boundary.rs:29` |
| `text_input` | **platform blocked** | No public API injects text into arbitrary iPhone apps from a host daemon. | `crates/mgo-backend-ios/src/public_boundary.rs:30` |
| `clipboard_read` | **platform blocked** | No general-purpose host API reads the iPhone system clipboard. | `crates/mgo-backend-ios/src/public_boundary.rs:31` |
| `clipboard_write` | **platform blocked** | No general-purpose host API writes the iPhone system clipboard. | `crates/mgo-backend-ios/src/public_boundary.rs:32` |
| `human_takeover` | **platform blocked** | Device-side human takeover signaling is not implemented for a real transport. | `crates/mgo-backend-ios/src/public_boundary.rs:33` |

## HarmonyOS

Source: `crates/mgo-backend-harmonyos/src/lib.rs:46`-`:90`.
Capability enum: `crates/mgo-backend-harmonyos/src/lib.rs:15`-`:25`.
Blocked reason for every blocked row
(`crates/mgo-backend-harmonyos/src/lib.rs:42`-`:43`): "No approved production
HarmonyOS daemon interface is established; UiTest is test-HAP-only."

| Capability | Status | Gating limitation / reason | Source |
|---|---|---|---|
| `discovery` | **platform blocked** | No approved production HarmonyOS daemon interface; UiTest is test-HAP-only. | `crates/mgo-backend-harmonyos/src/lib.rs:54`-`:56` |
| `trusted_pairing` | **platform blocked** | No approved production HarmonyOS daemon interface; UiTest is test-HAP-only. | `crates/mgo-backend-harmonyos/src/lib.rs:58`-`:60` |
| `accessibility_tree` | **platform blocked** | No approved production HarmonyOS daemon interface; UiTest is test-HAP-only. | `crates/mgo-backend-harmonyos/src/lib.rs:66`-`:68` |
| `clipboard` | **platform blocked** | No approved production HarmonyOS daemon interface; UiTest is test-HAP-only. | `crates/mgo-backend-harmonyos/src/lib.rs:82`-`:84` |
| `screen_observation` | mock only, not real-device verified | Deterministic mock lifecycle; no production transport. | `crates/mgo-backend-harmonyos/src/lib.rs:62`-`:64` |
| `touch_input` | mock only, not real-device verified | Deterministic mock lifecycle; no production transport. | `crates/mgo-backend-harmonyos/src/lib.rs:70`-`:72` |
| `key_input` | mock only, not real-device verified | Deterministic mock lifecycle; no production transport. | `crates/mgo-backend-harmonyos/src/lib.rs:74`-`:76` and `:78`-`:80` |
| `text_input` | mock only, not real-device verified | Deterministic mock lifecycle; no production transport. | `crates/mgo-backend-harmonyos/src/lib.rs:74`-`:76` and `:78`-`:80` |
| `human_takeover` | mock only, not real-device verified | Deterministic mock grant; the source states it is not cryptographic identity or production trust (`crates/mgo-backend-harmonyos/src/lib.rs:421`). | `crates/mgo-backend-harmonyos/src/lib.rs:86`-`:88` |

## Which Phase 1 surface capability touches which platform capability

The Phase 1 surface exposes the daemon's phone API, not a platform driver. The
platform rows above determine what the daemon can actually do once it is
reachable; the surface itself adds no platform authority.

| Phase 1 tool / CLI command | Platform capabilities it can reach | Real-device status today |
|---|---|---|
| `mgo_phase1_discover` / `mgo phase1 discover` | `discovery` | Android: implemented, not verified. iOS: blocked. HarmonyOS: blocked. |
| `mgo_phase1_observe_ui_tree` / `mgo phase1 observe-ui-tree` | `ui_tree` / `accessibility_tree` | Android: implemented, not verified. iOS: blocked. HarmonyOS: blocked. |
| `mgo_phase1_session` / `mgo phase1 session` | session/target state owned by the daemon | No platform capability of its own. |
| `mgo_phase1_submit_ai` / `mgo phase1 submit-ai` | `touch`, `key_input`, `text_input`, `ui_tree` | Android: implemented, not verified. iOS: blocked. HarmonyOS: mock only. |
| `mgo_phase1_dispatch_next` / `mgo phase1 dispatch-next` | the admitted operation | No platform capability of its own. |
| `mgo_phase1_human_takeover` / `mgo phase1 human-takeover` | `human_takeover` | Android: implemented, not verified. iOS: blocked. HarmonyOS: mock only. |
| `mgo_phase1_submit_human` / `mgo phase1 submit-human` | `touch`, `key_input`, `text_input` | Same as the AI action row. |
| `mgo_phase1_emergency_fence` / `mgo phase1 emergency-fence` | authority transition only | No platform capability of its own. |
| `mgo_phase1_claim_open` / `mgo phase1 claim-open` | claim/session authority | No platform capability of its own. |
| `mgo_phase1_release_human_grant` / `mgo phase1 release-human-grant` | grant authority | No platform capability of its own. |
| `mgo_phase1_recover` / `mgo phase1 recover` | runtime recovery | No platform capability of its own. |
| `mgo_phase1_audit_summary` / `mgo phase1 audit-summary` | audit read | No platform capability of its own. |
| `mgo_phase1_negotiate` / `mgo phase1 negotiate` | version negotiation | No platform capability of its own. |
| `mgo_phase1_capabilities` / `mgo phase1 capabilities` | reports this matrix's source rows | No I/O at all. |

## Summary counts

- Rows that are **blocked** or **platform blocked**: 2 (Android clipboard read
  and write) + 10 (iOS) + 4 (HarmonyOS) = **16**.
- Rows that are **implemented but not real-device verified**: 9 (Android ADB).
- Rows that are **mock only**: 11 (Android deterministic mock) + 5
  (HarmonyOS) = 16.
- Rows backed by a real-device measurement: **0**.

## Evidence that does not exist for this matrix

- No device, emulator, or simulator was connected or enumerated.
- No capability was executed, so no row was confirmed at runtime.
- No screenshot, video capture, UI-tree dump, or input injection was produced
  by this task.
- No Android, iOS, or HarmonyOS build was compiled (no Cargo invocation was
  permitted).
- The "reason" and "evidence" strings in this matrix are copied from the
  source declarations; they are not observations.

## Frozen-contract check for this report

```
$ git -C ~/orca/workspaces/mgo/phase1-phone-api-bridge diff --name-only e526ac3a227ac710c47093f28547139b37b05a07 -- crates/mgo-core crates/mgo-protocol
<no output>
```

`crates/mgo-core` and `crates/mgo-protocol` are byte-identical to the required
baseline tree, and no file was added or removed under either directory.
