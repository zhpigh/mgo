# Mobile embedded mode: a real native seam and an external SDK

Date: 2026-12-06
Branch: `zhpigh/phase1-mobile-native-and-sdk`
Base: `zhpigh/phase1-integrated-all` (branch point
`c7bfc4bd1f6d4009489b55e1c3f5541b719f2138`; the branch was merged forward to
`34e0168610dce5f1f88433acb2fe736097ef6c68` before the final gate, resolving only
`Cargo.lock` by regenerating it with cargo)
Work item: 149

## What was missing

`crates/mgo-phone-runtime` defined the `NativeBridge` and
`LocalIpcAuthenticator` seams, but only deterministic mocks implemented them.
`crates/mgo-harness` exposed MCP, CLI, Skill and script mappings, but no SDK
package and no consumption path outside the workspace. This change adds the
mobile embedded execution path and the fifth exposure surface.

## Result

* A real Android `NativeBridge` implementation that talks to the host app's
  accessibility service over a local `AF_UNIX` socket, verifies the peer uid,
  forwards a closed typed action, and maps the service's explicit effect
  classification onto `NativeExecution`.
* A real `LocalIpcAuthenticator` that derives the actor class from OS/broker
  evidence. Its public methods take no `ActorClass` argument.
* An end-to-end regression that drives the real bridge through the real
  `EmbeddedRuntime`, checks the payload at the device seam, and proves a human
  takeover cancels the dispatched operation.
* A versioned `sdk/mgo-sdk` package with its own manifest and policy, a
  committed consumption example, and an out-of-tree contract test that builds
  and runs that example outside the mgo workspace.

## (a) The real native bridge: Android accessibility

### Platform choice

Android, because it is the phone platform whose documented, non-privileged
interface for observing and driving *other* apps is available to an embedded
app. The relevant official documentation:

* `AccessibilityService` — <https://developer.android.com/reference/android/accessibilityservice/AccessibilityService>
* `AccessibilityService.getWindows()` — <https://developer.android.com/reference/android/accessibilityservice/AccessibilityService#getWindows()>
* `AccessibilityService.dispatchGesture(...)` — <https://developer.android.com/reference/android/accessibilityservice/AccessibilityService#dispatchGesture(android.accessibilityservice.GestureDescription,%20android.accessibilityservice.AccessibilityService.GestureResultCallback,%20android.os.Handler)>
* `AccessibilityService.performGlobalAction(int)` — <https://developer.android.com/reference/android/accessibilityservice/AccessibilityService#performGlobalAction(int)>
* `AccessibilityNodeInfo.performAction(int)` — <https://developer.android.com/reference/android/view/accessibility/AccessibilityNodeInfo#performAction(int)>
* `AccessibilityNodeInfo.ACTION_CLICK` and `ACTION_SET_TEXT` — <https://developer.android.com/reference/android/view/accessibility/AccessibilityNodeInfo#ACTION_CLICK>
* `GestureDescription` / `StrokeDescription` — <https://developer.android.com/reference/android/accessibilityservice/GestureDescription>
* Local IPC with `LocalServerSocket` — <https://developer.android.com/reference/android/net/LocalServerSocket>
* Kernel peer credentials used by that socket — `unix(7)`, `SO_PEERCRED` (Linux/Android), and `getpeereid(3)` (macOS/BSD)

No third-party source was copied, translated, or adapted. The Android API
names above are the documented platform surface; the Rust protocol and mapping
in this repository are original.

### Two-part on-device path

Rust cannot call the Java accessibility methods without a JVM, so the path is
split at an explicit, versioned local-IPC contract:

1. **Rust bridge** (`crates/mgo-phone-runtime/src/android_accessibility.rs`).
   This is the compiled, tested half. It connects to the host app's
   accessibility-service socket, reads the kernel's peer uid and refuses a
   socket owned by another uid, writes one newline-delimited JSON request, and
   maps the reply to `NativeExecution`.
2. **Host-app accessibility service** (Android, not compiled in this
   repository). It is the documented platform half: it owns the
   `AccessibilityService`, calls `getWindows`, `performAction`, `dispatchGesture`
   and `performGlobalAction`, and reports an explicit effect classification.
   Its wire contract is the `BridgeRequest` / `ServiceReply` pair in the Rust
   module.

The split is stated plainly because it is the truth: the Rust half is real IPC
and real result mapping; the Android half is a documented contract, not code
compiled by this workspace. The capability matrix below marks each row
accordingly.

### Wire contract

`BRIDGE_PROTOCOL_VERSION = 1`. One request and one reply per connection.

Requests: `discover`, `execute { operation_id, action }`, `cancel {
operation_id }`, `release_held_input`.

Actions (`AndroidAction`): `tap_node`, `tap_point`, `set_text`, `global_action`
(`back`, `home`, `recents`, `notifications`), `swipe`.

Replies (`ServiceReply`): `discovered`, `completed`, `failed_no_effect`,
`partial_effect`, `outcome_unknown`, `pending`, `cancelled`,
`cancel_unsupported`, `released`, `release_unsupported`, `refused`, `error`.

### Failure mapping

The mapping is deliberately asymmetric; an ambiguous failure is never reported
as a clean one.

| Condition | `NativeExecution` / result |
|---|---|
| Payload is not a valid action (nothing was sent) | `FailedNoEffect` |
| Connect refused, or peer uid is not this app (nothing was sent) | `FailedNoEffect` for execute; `Err` for cancel/release |
| Service replies `completed` | `Completed` |
| Service replies `failed_no_effect` or `refused` | `FailedNoEffect` |
| Service replies `partial_effect` | `PartialEffect` |
| Service replies `outcome_unknown` | `OutcomeUnknown` |
| Service replies `error` (it may have begun the action) | `OutcomeUnknown` |
| Write started but the reply timed out, was truncated, was malformed, or named another operation | `Err`, which the runtime records as `OutcomeUnknown` |

`cancel` is honest: Android's accessibility API documents no cancellation
primitive for an already-dispatched gesture, so a service that cannot cancel
replies `cancel_unsupported` and the bridge returns an error. It never reports
a cancellation that did not happen.

`release_held_input` is honest: the accessibility gesture model has no
persistent held-input state between operations. A successful reply means the
service verified that no held input remains; a service that cannot verify
replies `release_unsupported` and the bridge returns an error.

## (b) The real local IPC authenticator

`crates/mgo-phone-runtime/src/host_app.rs` adds:

* `AppPeerEvidence` — uid facts recorded by the OS broker.
* `HumanPresence` — an OS user-authentication attestation.
* `OsEvidenceBroker` — the trusted platform boundary. No method accepts an
  `ActorClass`.
* `BrokeredLocalIpcAuthenticator<B>` — derives the class:
  * `HostApp` only when the peer uid equals the host uid **and** the observed
    installation id matches the claimed one.
  * `LocalHuman` only when the broker reports a completed OS user
    authentication, in the foreground, with the screen unlocked.
* `PeerCredentialBroker` (Unix) — reads both the peer uid and the host uid from
  the kernel (`SO_PEERCRED` / `getpeereid`). Neither is a caller argument.

A caller of `LocalIpcAuthenticator` cannot supply a class. The returned
`LocalActor` is constructed with a crate-private constructor, so external code
cannot mint one at all. The app path can never return `LocalHuman`, and the
human path can never return `HostApp`; a unit test asserts both directions.

On Android the production broker would obtain the peer uid from the Binder
caller and verify the package signature with `PackageManager`, and would obtain
human presence from `BiometricPrompt` / the device-credential prompt. The
Unix broker in this repository is the compiled, deterministic proof of the
derivation logic; the Android broker is the documented platform adapter.

## (c) End-to-end regression

`real_bridge_reaches_the_device_seam_with_the_expected_payload` starts a real
`AF_UNIX` service in-process, connects the real `AndroidAccessibilityBridge`,
discovers a target, submits an action through the real `EmbeddedRuntime`, and
asserts that the service received the exact `operation_id` and `AndroidAction`
payload and that the runtime recorded `Completed`.

`human_takeover_through_the_real_authenticator_stops_the_operation` dispatches
an action that the service reports as `pending`, then performs a human takeover
through `HostAppContract` and the real `BrokeredLocalIpcAuthenticator`. It
asserts the service received a `cancel` for that operation, the runtime status
is `CancelRequested` with `lease_invalidated`, the lease is gone, and a further
dispatch is refused with `LifecycleFenced`.

Both tests are deterministic, need no device, and exercise the production
bridge, not a mock.

## (d) The external SDK package

`sdk/mgo-sdk` is a separate package with its own manifest:

* `SDK_API_VERSION = 1.0` and `SDK_PACKAGE_VERSION` from `Cargo.toml`.
* `VERSIONING_POLICY` and `[package.metadata.mgo]`: semver; the major tracks
  WP1; additive changes within a major; an unknown delivery never becomes
  retryable through a minor release.
* `MgoSdk<C: CommonClient>` with one method per operation: `negotiate`,
  `discover`, `session`, `acquire_lease`, `renew_lease`, `release_lease`,
  `observe`, `observe_target`, `act`, `cancel`, `takeover`, `fence`,
  `release_grant`, `audit`, `phone` (the eight daemon phone routes, including
  `recover`), and a generic `call`.
* `Operation::ALL` names the twelve-operation vocabulary and states each
  operation's mapping.
* `SdkError` carries only the protocol taxonomy, retryability and delivery
  disposition. `retry_permitted` is true only for a retryable, provably-unsent
  error; `reconciliation_required` is true for an unknown delivery.
* `confirm_effect` reads the authoritative `OperationOutcome`; it returns
  `None` when there is no operation result, so transport success is never an
  effect.

The SDK creates no claim, session, lease, grant, idempotency key, or fence
epoch, and it synthesises no credential. It is a presentation mapping over
`mgo-harness`, which is a presentation mapping over the frozen WP1 protocol.

## (e) The out-of-tree contract test

`sdk/example-out-of-tree` is its own Cargo workspace, depends on `mgo-sdk` by
path, and uses only the SDK's re-exported surface. It contains no reference to
`mgo_harness`, `mgo_core`, or `mgo_protocol`.

`tests/integration/sdk_contract.py`:

1. checks the SDK manifest's versioning metadata and required public items;
2. checks that the example declares its own `[workspace]` and does not reach
   past the SDK;
3. copies the example's `main.rs` into a temporary crate **outside the
   repository**, points it at `sdk/mgo-sdk` by absolute path, runs
   `cargo run`, and requires the `SDK_CONTRACT_OK` marker.

Because the consumer is a different package in a different workspace, removing
or renaming a public SDK item breaks it even if the SDK's own tests still pass.

## (f) Same rules as every other surface

The SDK exposes the same operation vocabulary and the same error taxonomy as
MCP, CLI, Skill and custom scripts. It creates no authority, persists no
credential, exposes no action text or raw identifier in a stable error,
reconciles unknown delivery by stable identity, treats cancellation as a
request rather than a rollback, and cannot claim held-input cleanup the backend
does not support.

## (g) Capability matrix

Status vocabulary:

* **implemented** — the Rust code exists and is the production path.
* **compile-proved** — it builds in the hosted lane.
* **deterministically tested** — a test exercises it without a device.
* **documented contract** — the Android half is specified but not compiled by
  this workspace.
* **device-verified** — observed on a named physical device.

| Capability | Status | Device-verified |
|---|---|---|
| Target discovery (`getWindows` contract) | implemented, compile-proved, deterministically tested | no |
| Tap a node (`ACTION_CLICK`) | implemented, compile-proved, deterministically tested | no |
| Tap a point (`dispatchGesture`) | implemented, compile-proved, deterministically tested | no |
| Set text (`ACTION_SET_TEXT`) | implemented, compile-proved, deterministically tested | no |
| Global action (`performGlobalAction`) | implemented, compile-proved, deterministically tested | no |
| Swipe (`dispatchGesture`) | implemented, compile-proved, deterministically tested | no |
| Cancel | implemented; honest `cancel_unsupported` where the platform cannot cancel | no |
| Release held input | implemented; verified no-held-input or explicit `release_unsupported` | no |
| Effect classification (five outcomes) | implemented, compile-proved, deterministically tested | no |
| Peer-uid authentication (`SO_PEERCRED` / `getpeereid`) | implemented, compile-proved, deterministically tested on this host | no |
| OS-attested human class | derivation implemented and tested; Android `BiometricPrompt` broker is a documented contract | no |
| Android accessibility service half | documented contract | no |
| External SDK surface | implemented, compile-proved, deterministically tested | no |
| Out-of-tree SDK consumption | implemented and exercised by the contract script | no |

**No row is device-verified.** No phone, emulator, or simulator was connected.
No permission was requested or changed on any device. The Android service half
is a documented contract, not compiled here, and the report says so rather than
implying a working end-to-end device path.

## Limitations

* The Android accessibility service is not compiled in this repository. The
  Rust bridge is the production client; the service is the host app's
  documented responsibility.
* The Android `BiometricPrompt` / `PackageManager` broker is not compiled here.
  The authenticator derivation and the Unix peer-credential broker are.
* No device observation exists, so no capability row is above
  "deterministically tested".
* The SDK is not published to a registry. A consumer pins a path or git
  dependency at the audited commit.
* On the maintainer's macOS host, the full local `just check` gate fails two
  base-owned, environment-dependent tests that this branch does not touch:
  `an_unbounded_child_stream_is_cut_off_at_the_output_bound`
  (`mgo-backend-harmonyos`) expects a bounded read to win a 2 s deadline, which
  the loaded host missed; it passes when run alone. `native_macos_geometry_is_live_and_valid`
  (`mgo-backend-macos`) needs an active main display, which the headless
  session did not have; it is `#[cfg(target_os = "macos")]` and does not run on
  the Linux hosted lane. Every other local stage passed. The hosted lane is the
  authoritative compile/test channel.

## Reproduction

```
python3 tests/integration/sdk_contract.py
cargo test -p mgo-phone-runtime
cargo test -p mgo-sdk
```

The hosted lane runs the same tests through `just check`; the evidence file
records the exact tested commit and run identifiers.
