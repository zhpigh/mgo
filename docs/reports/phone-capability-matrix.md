# Phase 1 phone capability matrix

Date: 2026-12-06
Task: `task_5339907605ed` (item 119 follow-up)
Source branch: `zhpigh/phase1-phone-api-bridge` (item 119 documentation follow-up)
Landed branch: `zhpigh/phase1-integrated-all`
Worktree: `~/orca/workspaces/mgo/phase1-integrate`
Required baseline tree: `e526ac3a227ac710c47093f28547139b37b05a07`

**Accuracy refresh (item 150).** The status rows below were re-read from the
live source on the current master head `42bcfd0`, not from the older
baseline recorded above. The iOS section now reports the merged
`NativeIosAdapter` over usbmux/lockdown/WDA; the Android section reports the
compiled `AdbAndroidBackend` adapter and the on-device accessibility bridge;
and the HarmonyOS section cites the merged `HdcTransport`. The historical
provenance lines above are left as written.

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
| `implemented transport, not real-device verified` | Implemented in the real compiled transport and exercised by deterministic fake-connector or loopback regressions, but never run against hardware. |
| `implemented and deterministically tested, not device-verified` | The production code path exists and a deterministic test exercises it without a device. |
| `blocked` | The compiled code fails closed for this capability: the platform boundary forbids it, or the operation returns `Unsupported`. |
| `platform blocked` | No public platform API permits the capability from a host daemon. |
| `not implemented in the compiled crate` | The compiled crate exposes no operation for this capability at all. |

**No device, emulator, or simulator was contacted for this matrix.** No row
below is backed by a runtime observation; every row is read from the compiled
source at the cited line, and the "Live source" column is the only evidence
offered.

**Citation rule.** Every citation points into a file declared by that crate's
`lib.rs`. Android's `adb.rs` and `human.rs` are now compiled and exported
(`crates/mgo-backend-android/src/lib.rs:15`, `18`); its `journal.rs` and the
legacy full `mock.rs` remain inactive reference material. iOS's `journal.rs`
remains inactive, while `native.rs`, `usbmux.rs`, `lockdown.rs` and `wda.rs`
are declared at `crates/mgo-backend-ios/src/lib.rs:15-18`. HarmonyOS's
`idempotency.rs`, `observation.rs` and `wp1.rs` remain inactive reference
material. In the tables, `android/`, `ios/`, and `harmonyos/` abbreviate
`crates/mgo-backend-<platform>/src/`; every backend citation uses that
crate-qualified prefix.

"Compiled" here means "reachable from the crate's module declarations in
`lib.rs`". No Cargo invocation was permitted for this task, so this was
verified by reading each `lib.rs`, not by running a compiler.

## Android — compiled crate

Declared modules (`crates/mgo-backend-android/src/lib.rs:15-20`): `adb`,
`device`, `error`, `human`, `mock_transport`, `transport`. `adb.rs` is the
compiled `Backend`/`AndroidAdapter` adapter over `AdbTransport`, and `human.rs`
is its compiled human-grant registry (`lib.rs:3-7`, `15-20`, `22-33`). The
request journal and the legacy full mock adapter remain inactive reference
material.

The compiled crate now implements `AndroidAdapter::capability_matrix()` in
`AdbAndroidBackend` (`crates/mgo-backend-android/src/adb.rs:104-137`). That
matrix is the live truth for the selectable ADB backend. The Android rows below
also cite the live transport implementations and the `AndroidTransport` trait
defaults that fail closed with `Err(AndroidError::Unsupported)`
(`crates/mgo-backend-android/src/device.rs:230-241`).

### Android — ADB transport (live)

Source: `crates/mgo-backend-android/src/adb.rs` (the compiled
`AndroidAdapter` and its `capability_matrix`, `104-137`; declared at
`lib.rs:15`), `crates/mgo-backend-android/src/transport.rs` (the ADB command
transport, declared at `lib.rs:20`), and `crates/mgo-backend-android/src/device.rs`
(the traits and fail-closed defaults, declared at `lib.rs:16`). The lower-level
`AdbTransport` does not override the clipboard/power/window trait defaults; the
adapter overrides power and window by mapping them to device key events and
returns `Unsupported` for clipboard.

| Capability | Status | Gating limitation / reason | Live source |
|---|---|---|---|
| `discovery` | not real-device verified | `AdbAndroidBackend` maps to `AdbTransport::discover` (`adb devices -l`); no hardware validation performed. | `android/adb.rs:107`, `android/transport.rs:175-207` |
| `video_observation` | not real-device verified | `adb exec-out screencap -p` over public ADB behavior; no hardware validation performed. | `android/adb.rs:108`, `android/transport.rs:264-287` |
| `ui_tree` | not real-device verified | `adb exec-out uiautomator dump /dev/tty`; no hardware validation performed. | `android/adb.rs:109`, `android/transport.rs:289-309` |
| `touch` | not real-device verified | `adb shell input tap` / `input swipe`; no hardware validation performed. | `android/adb.rs:110`, `android/transport.rs:311-337` |
| `key_input` | not real-device verified | `adb shell input keyevent`, key name validated; no hardware validation performed. | `android/adb.rs:111`, `android/transport.rs:328-333` |
| `text_input` | not real-device verified | `adb shell input text`, length-bounded to 65 536 bytes; no hardware validation performed. | `android/adb.rs:112`, `android/transport.rs:322-327` |
| `power_control` | not real-device verified | `AdbAndroidBackend` maps Toggle / ScreenOn / ScreenOff to keyevents 26 / 224 / 223 over `execute_device_input`; no hardware validation performed. | `android/adb.rs:113`, `176-186` |
| `window_control` | not real-device verified | `AdbAndroidBackend` maps Home / Back / Recents to keyevents 3 / 4 / 187 over `execute_device_input`; no hardware validation performed. | `android/adb.rs:114`, `188-199` |
| `clipboard_read` | **blocked** | `AdbAndroidBackend` returns `AndroidError::Unsupported`; the `AndroidTransport` trait default also fails closed. | `android/adb.rs:124-129`, `168-170`, `android/device.rs:230-232` |
| `clipboard_write` | **blocked** | Same: the adapter returns `AndroidError::Unsupported` and the trait default fails closed. | `android/adb.rs:130-135`, `172-174`, `android/device.rs:233-235` |
| `human_takeover` | not real-device verified | `AdbAndroidBackend` implements `HumanTakeoverAuthority` over the compiled `HumanGrantRegistry`; without a broker verifier it fails closed with `BrokerUnavailable`. The daemon currently constructs it with `None`, so the daemon path fails closed until a verifier is supplied. No hardware validation performed. | `android/adb.rs:115`, `205-257`, `crates/mgo-daemon/src/main.rs:380` |

### Android — deterministic mock transport (live)

Source: `crates/mgo-backend-android/src/mock_transport.rs` (declared at
`crates/mgo-backend-android/src/lib.rs:10`).

| Capability | Status | Gating limitation / reason | Live source |
|---|---|---|---|
| `discovery` | implemented (mock) | Deterministic mock transport; not real-device verified. | `android/mock_transport.rs:135-143` |
| `video_observation` | implemented (mock) | Deterministic 1×1 PNG frame; not real-device verified. | `android/mock_transport.rs:167-179` |
| `ui_tree` | implemented (mock) | Deterministic single-node tree; not real-device verified. | `android/mock_transport.rs:181-199` |
| `touch` | implemented (mock) | Deterministic device-input recording; not real-device verified. | `android/mock_transport.rs:201-205` |
| `key_input` | implemented (mock) | Same deterministic device-input path; not real-device verified. | `android/mock_transport.rs:201-205` |
| `text_input` | implemented (mock) | Same deterministic device-input path; not real-device verified. | `android/mock_transport.rs:201-205` |
| `clipboard_read` | implemented (mock) | In-memory mock clipboard; not real-device verified. | `android/mock_transport.rs:207-211` |
| `clipboard_write` | implemented (mock) | In-memory mock clipboard, length-bounded to 65 536 bytes; not real-device verified. | `android/mock_transport.rs:213-221` |
| `power_control` | implemented (mock) | Recorded, deterministic mock power command; not real-device verified. | `android/mock_transport.rs:223-230` |
| `window_control` | implemented (mock) | Recorded, deterministic mock window command; not real-device verified. | `android/mock_transport.rs:232-239` |
| `human_takeover` | **not implemented in this mock transport** | The mock transport implements no human-takeover operation; human grants are daemon-owned, and the compiled `HumanGrantRegistry` belongs to the ADB adapter, not the mock. | `android/mock_transport.rs:130-246`, `android/adb.rs:205-257`, `android/lib.rs:18` |

Note: these rows are implemented against a deterministic mock, not a device.
They do not make the ADB transport real-device capable, and the selectable ADB
adapter above does not make the mock rows device-verified.

## Android — on-device accessibility bridge and external SDK (compiled outside the backend crates)

Source: `crates/mgo-phone-runtime/src/android_accessibility.rs` (declared at
`crates/mgo-phone-runtime/src/lib.rs:9`). This is the Rust half of a two-part
on-device path: it connects to the host app's Android `AccessibilityService`
over a filesystem `AF_UNIX` socket, verifies the server uid against its own
(`android_accessibility.rs:14-22`, `232-278`), writes a closed typed request,
and maps the service's explicit effect classification onto the runtime's
`NativeExecution` (`android_accessibility.rs:280-390`). The Android service
half performs the documented accessibility calls and is a documented contract,
not code compiled in this repository. The external SDK is `sdk/mgo-sdk`
(`sdk/mgo-sdk/src/lib.rs:56-59`); out-of-tree consumption is exercised by
`sdk/example-out-of-tree/src/main.rs:33-38`.

| Capability | Status | Gating limitation / reason | Live source |
|---|---|---|---|
| Target discovery | implemented and deterministically tested, not device-verified | Maps the service's documented `getWindows` contract to local targets; no device observation. | `android_accessibility.rs:281-303` |
| Tap a node / tap a point / swipe | implemented and deterministically tested, not device-verified | Typed `ACTION_CLICK` / `dispatchGesture` requests to the service; no device observation. | `android_accessibility.rs:51-115`, `304-352` |
| Set text / global action | implemented and deterministically tested, not device-verified | `ACTION_SET_TEXT` / `performGlobalAction`; text is carried only in the request and is never logged or retained. | `android_accessibility.rs:51-115`, `304-352` |
| Cancel / release held input | implemented; honest `cancel_unsupported` / `release_unsupported` when the service cannot confirm | The bridge never claims a cancellation or a release it did not observe. | `android_accessibility.rs:353-390` |
| Effect classification | implemented and deterministically tested, not device-verified | Maps the service's explicit outcomes; a reply naming another operation is uncertain, never success. | `android_accessibility.rs:129-219` |
| Peer-uid authentication | implemented and deterministically tested, not device-verified | Kernel `SO_PEERCRED` / `getpeereid(3)` uid, not a caller argument. | `crates/mgo-phone-runtime/src/host_app.rs:221-260`, `peer_cred.rs:4-24` |
| OS-attested human class | derivation implemented and tested; the Android `BiometricPrompt` broker is a documented contract | `BrokeredLocalIpcAuthenticator` derives the actor class from broker evidence, never from a caller argument; no device observation. | `crates/mgo-phone-runtime/src/host_app.rs:160-219` |
| External SDK surface | implemented and deterministically tested, not device-verified | A versioned facade over `mgo-harness`; it owns no authority. | `sdk/mgo-sdk/src/lib.rs:56-59` |

No device, emulator or simulator was contacted, so no row above is
device-verified.

## iOS — merged native usbmux/lockdown/WDA transport (live)

Source: `NativeIosAdapter::capability_matrix`, `crates/mgo-backend-ios/src/native.rs:204-246`.
The adapter is exported at `crates/mgo-backend-ios/src/lib.rs:26`, and its
usbmux/lockdown/WDA modules are declared at
`crates/mgo-backend-ios/src/lib.rs:15-18`.

Every record uses `VerificationState::NotRealDeviceVerified`: the implemented
rows say so at `native.rs:633-641` and the blocked rows at `native.rs:643-651`.
The evidence string records that no named-host device observation exists
(`native.rs:42-44`). No iOS device was contacted, so no row is device-verified.

| Capability | Status | Gating limitation / reason | Live source |
|---|---|---|---|
| `discovery` | implemented transport, not real-device verified | usbmux `ListDevices` over the local usbmuxd socket. | `ios/native.rs:207-210` |
| `trusted_local_pairing` | **blocked** | Pair-record provisioning is not implemented; the adapter never reads or writes a pairing record and reports `PairingRequired` / `TrustRevoked` instead. | `ios/native.rs:211-215` |
| `screen_observation` | **blocked** | WDA screenshot/source is not implemented; observation fails closed with `CapabilityUnavailable`. | `ios/native.rs:216-219`, `380-387` |
| `ui_tree` | **blocked** | The WDA accessibility source is not implemented; it fails closed. | `ios/native.rs:220-223` |
| `touch_input` | implemented transport, not real-device verified | WDA `/wda/tap` and `/wda/dragfromtoforduration` over the usbmux port-forward seam. | `ios/native.rs:224-227`, `461-463` |
| `key_input` | implemented transport, not real-device verified | WDA `/wda/pressButton` for the home and volume buttons only; arbitrary keys are refused. | `ios/native.rs:228-231`, `465-468` |
| `text_input` | implemented transport, not real-device verified | WDA `/wda/keys`. | `ios/native.rs:232`, `464` |
| `clipboard_read` | **blocked** | WDA pasteboard access is not implemented; it fails closed. | `ios/native.rs:233-236` |
| `clipboard_write` | **blocked** | WDA pasteboard access is not implemented; it fails closed. | `ios/native.rs:237-240` |
| `human_takeover` | implemented transport, not real-device verified | Local human-grant gate; beginning takeover immediately refuses AI-lease input. It is an authority-side gate, not a device-side primitive. | `ios/native.rs:241-244`, `489-547` |

### iOS — compiled public platform boundary (not the merged transport)

`PublicPlatformBoundary` is compiled and exported (`crates/mgo-backend-ios/src/lib.rs:12`,
`27`), but it is a fail-closed platform-refusal surface, **not** the merged
transport. Its ten rows remain `platform_blocked`; it returns
`IosError::Unsupported` for discovery and pairing
(`crates/mgo-backend-ios/src/public_boundary.rs:22-48`). It is retained for
callers that need the refusal surface and it must not be read as the current
iOS capability status.

| Capability | Status | Official-API limitation that gates it | Live source |
|---|---|---|---|
| `discovery` | **platform blocked** in this boundary | `DeviceDiscoveryUI` is user-mediated discovery/pairing, not arbitrary system-wide control. | `ios/public_boundary.rs:25` |
| `trusted_local_pairing` | **platform blocked** in this boundary | This boundary implements no credential provider. | `ios/public_boundary.rs:26` |
| `screen_observation` | **platform blocked** in this boundary | Public capture APIs require an eligible app context and user-mediated capture. | `ios/public_boundary.rs:27` |
| `ui_tree` | **platform blocked** in this boundary | `UIAccessibility` exposes the calling app's interface, not arbitrary cross-app UI. | `ios/public_boundary.rs:28` |
| `touch_input` | **platform blocked** in this boundary | This boundary exposes no touch injection. | `ios/public_boundary.rs:29` |
| `key_input` | **platform blocked** in this boundary | This boundary exposes no key injection. | `ios/public_boundary.rs:30` |
| `text_input` | **platform blocked** in this boundary | This boundary exposes no text injection. | `ios/public_boundary.rs:31` |
| `clipboard_read` | **platform blocked** in this boundary | No general-purpose host API reads the iPhone system clipboard. | `ios/public_boundary.rs:32` |
| `clipboard_write` | **platform blocked** in this boundary | No general-purpose host API writes the iPhone system clipboard. | `ios/public_boundary.rs:33` |
| `human_takeover` | **platform blocked** in this boundary | This boundary implements no takeover signaling. | `ios/public_boundary.rs:34` |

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

This mock adapter does not weaken the native-transport rows above: it is a
deterministic contract, not a real-device or real-transport path.

## HarmonyOS

Source: `crates/mgo-backend-harmonyos/src/lib.rs:79-123` (capability matrix) and
`crates/mgo-backend-harmonyos/src/hdc.rs` (real transport). The live surface is
the real `HdcTransport` over documented `hdc` commands plus
`MockHarmonyTransport`; `idempotency.rs`, `observation.rs` and `wp1.rs` remain
inactive reference material.

No HarmonyOS host was connected while the transport was written. The
implemented rows are compile-proved and exercised by deterministic
fake-connector tests only, so they are **not real-device verified**. The blocked
rows are `PlatformBlocked` with the reasons declared at `lib.rs:71-74`; they are
not candidates for a real-device claim either. The observation is recorded in
`evidence/phase1-harmonyos-hdc-transport-2026-12-06.md`.

| Capability | Status | Gating limitation / reason | Live source |
|---|---|---|---|
| `discovery` | implemented transport, not real-device verified | Parses the documented `hdc list targets -v` device/state list. | `harmonyos/src/hdc.rs:426-442` |
| `trusted_pairing` | **platform blocked** | hdc device authorization is a user-side USB-debugging handshake; the transport only reads the documented authorization state and never requests, grants, or modifies a device permission. | `harmonyos/src/lib.rs:71`, `90-93` |
| `accessibility_tree` | **platform blocked** | The UI-tree path is not implemented in this transport; uitest is a separate device-side test tool with its own HAP/permission boundary. | `harmonyos/src/lib.rs:72`, `98-101` |
| `clipboard` | **platform blocked** | Clipboard access is not part of `HarmonyTransport` and must not be emulated through the input path. | `harmonyos/src/lib.rs:73`, `114-117` |
| `screen_observation` | implemented transport, not real-device verified | Documented `snapshot_display -f` plus bounded `file recv`; the temporary capture is private and removed immediately. | `harmonyos/src/hdc.rs:509-568` |
| `touch_input` | implemented transport, not real-device verified | Documented `uinput -T -d/-u` tap and `uinput -T -m` swipe. | `harmonyos/src/hdc.rs:571-582`, `725-730` |
| `key_input` | implemented transport, not real-device verified | Documented numeric OpenHarmony key codes through `uinput -K -d/-u`. | `harmonyos/src/hdc.rs:571-582`, `737-740` |
| `text_input` | implemented transport, not real-device verified | Documented `uinput -K -t`, shell-quoted and size-bounded. | `harmonyos/src/hdc.rs:571-582`, `731-736` |
| `human_takeover` | **platform blocked** | No documented device-side primitive cancels input already accepted by `uinput`; `cancel_and_confirm` refuses with `BackendUnavailable` instead of claiming a cancellation. | `harmonyos/src/lib.rs:74`, `118-121`, `hdc.rs:584-590` |

## Which Phase 1 surface capability touches which platform capability

The Phase 1 surface exposes the daemon's phone API, not a platform driver. The
platform rows above determine what the daemon can actually do once it is
reachable; the surface itself adds no platform authority.

| Phase 1 tool / CLI command | Platform capabilities it can reach | Real-device status today |
|---|---|---|
| `mgo_phase1_discover` / `mgo phase1 discover` | `discovery` | Android ADB: implemented, not verified. iOS: implemented usbmux transport, not verified. HarmonyOS: implemented transport, not verified. |
| `mgo_phase1_observe_ui_tree` / `mgo phase1 observe-ui-tree` | `ui_tree` / `accessibility_tree` | Android ADB: implemented, not verified. iOS: `ui_tree` platform blocked. HarmonyOS: accessibility tree platform blocked. |
| `mgo_phase1_session` / `mgo phase1 session` | session/target state owned by the daemon | No platform capability of its own. |
| `mgo_phase1_submit_ai` / `mgo phase1 submit-ai` | `touch`, `key_input`, `text_input`, `ui_tree` | Android ADB: implemented, not verified. iOS: touch/key/text implemented over WDA (key limited to hardware buttons), not verified. HarmonyOS: implemented transport, not verified. |
| `mgo_phase1_dispatch_next` / `mgo phase1 dispatch-next` | the admitted operation | No platform capability of its own. |
| `mgo_phase1_human_takeover` / `mgo phase1 human-takeover` | `human_takeover` | Android: the ADB adapter implements `HumanTakeoverAuthority`, but the daemon constructs it without a verifier, so it fails closed with `BrokerUnavailable`; the human grant is daemon-owned. iOS: local human-grant gate implemented, not verified. HarmonyOS: transport refuses cancellation; platform blocked. |
| `mgo_phase1_submit_human` / `mgo phase1 submit-human` | `touch`, `key_input`, `text_input` | Same as the AI action row. |
| `mgo_phase1_emergency_fence` / `mgo phase1 emergency-fence` | authority transition only | No platform capability of its own. |
| `mgo_phase1_claim_open` / `mgo phase1 claim-open` | claim/session authority | No platform capability of its own. |
| `mgo_phase1_release_human_grant` / `mgo phase1 release-human-grant` | grant authority | No platform capability of its own. |
| `mgo_phase1_recover` / `mgo phase1 recover` | runtime recovery | No platform capability of its own. |
| `mgo_phase1_audit_summary` / `mgo phase1 audit-summary` | audit read | No platform capability of its own. |
| `mgo_phase1_negotiate` / `mgo phase1 negotiate` | version negotiation | No platform capability of its own. |
| `mgo_phase1_capabilities` / `mgo phase1 capabilities` | reports this matrix's source rows | No I/O at all. |

## Summary counts

The live-transport tables counted here are Android ADB transport (11 rows),
Android deterministic mock transport (11 rows), iOS merged native transport
(10 rows), iOS deterministic mock adapter (10 rows), and HarmonyOS (9 rows):
**51** capability rows. The Android on-device bridge table is counted
separately below. The iOS `PublicPlatformBoundary` table and the status
vocabulary at the top are not rows in this total.

- Rows that are **blocked** or **platform blocked** in the live transports: 2
  (Android ADB adapter: clipboard read, clipboard write) + 5 (iOS native:
  trusted local pairing, screen observation, UI tree, clipboard read, clipboard
  write) + 4 (HarmonyOS: trusted pairing, accessibility tree, clipboard, human
  takeover) = **11**.
- Rows that are **implemented and not real-device verified**: 9 (Android ADB
  adapter: discovery, video, UI tree, touch, key, text, power, window,
  human takeover) + 5 (iOS native: discovery, touch, key, text, human takeover)
  + 5 (HarmonyOS: discovery, screen, touch, key, text) = **19**. The Android
  rows carry the status `not real-device verified`; the iOS and HarmonyOS rows
  carry `implemented transport, not real-device verified`.
- Rows that are **implemented (mock)**: 10 (Android mock transport) + 10 (iOS
  mock adapter) = **20**. HarmonyOS has no mock capability rows in this matrix:
  its `capability_matrix()` (`crates/mgo-backend-harmonyos/src/lib.rs:79-123`)
  reports only the five transport and four platform-blocked rows tabulated
  above. `MockHarmonyTransport` (`crates/mgo-backend-harmonyos/src/lib.rs:267-359`)
  is a deterministic test double for the `HarmonyTransport` seam (discover,
  connect, request_permission, observe, input, cancel_and_confirm, close); the
  crate declares no per-capability mock statuses, and its mock-status variant
  `MockImplementedNotRealDeviceVerified` (`lib.rs:52`) is never used.
- Rows that are **not implemented in the mock transport**: 1 (Android mock
  transport: `human_takeover`, whose status is "not implemented in this mock
  transport").
- The categories above sum to 11 + 19 + 20 + 1 = **51**, matching the five
  live-transport tables.
- Android on-device bridge rows (separate table): **8**, all implemented and
  deterministically tested where the platform supports the operation; the
  Android service half is a documented contract. None is device-verified.
- Rows backed by a real-device measurement: **0**. Rows backed by a named-host
  observation for any phone platform: **0**.
- The ten `platform_blocked` rows of the compiled iOS `PublicPlatformBoundary`
  are a separate refusal surface, not the merged transport, and are not counted
  in the live-transport totals above.

## Evidence that does not exist for this matrix

- No device, emulator, or simulator was connected or enumerated.
- No capability was executed, so no row was confirmed at runtime.
- No screenshot, video capture, UI-tree dump, or input injection was produced
  by this task.
- The original matrix was written without a Cargo invocation; "compiled" there
  meant reachable from the crate's `lib.rs` module declarations. The merged
  head `42bcfd0` is green on the hosted CI lanes, so the cited crates compile
  and their deterministic suites pass there. This document still reports source
  statuses, not runtime measurements.
- The reason and evidence strings quoted in this matrix are copied from the
  compiled source declarations; they are not observations.
- The Android ADB rows are read from `AdbAndroidBackend::capability_matrix`
  (`adb.rs:104-137`) and the live transport implementations, not from the
  `AndroidTransport` trait defaults alone. The on-device bridge rows are read
  from `crates/mgo-phone-runtime/src/android_accessibility.rs`.

## Frozen-contract check for this report

```
$ git -C ~/orca/workspaces/mgo/phase1-integrate diff --name-only e526ac3a227ac710c47093f28547139b37b05a07 -- crates/mgo-core crates/mgo-protocol
<no output>
```

`crates/mgo-core` and `crates/mgo-protocol` are byte-identical to the required
baseline tree, and no file was added or removed under either directory.
