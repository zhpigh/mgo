# Android B1 server capability increment — 2026-12-08

This is a source/fake-device increment only. It is **not** B1 physical acceptance and does not authorize a hardware run.

## Scope

The B1 daemon lane now has the missing backend pieces without changing shared Phone API DTOs, API versions, authority runtime types, frame-subscription types, or the mirror frontend:

- `mgo-backend-android/src/transport/launch.rs` keeps one exact USB serial + numeric `transport_id` binding and now exposes bounded `dispatch_input` and `capture_frame` methods. Each operation re-checks positive USB presence and target identity immediately before the command; no shell, host pointer, keyboard, scrcpy, or ADB PATH fallback is available.
- `mgo-daemon/src/launch_mac.rs` builds an in-memory frame provider for the exact `DeviceSession`. It emits the existing `FrameSubscriptionKey`, `FrameDeliveryToken`, `FrameMetadata`, and `DisplayTransform` types and assigns a monotonic frame sequence and transform generation. Pixel bytes are transient and are not journaled, audited, or persisted.
- `mgo-daemon/src/launch_mac/phone_private.rs` is a daemon-private B1 route for `frame_next` and `frame_input`. `frame_next` returns a FrameReady projection plus transient base64 pixels. `frame_input` checks exact device/session/stream/subscription/frame sequence/credit generation/transform generation, then installs a one-shot private frame authorization before calling the shared `SessionRuntime::submit_human`; the runtime still performs the authoritative claim/session/fence/grant check, and the USB adapter repeats device/session/claim/fence/caller checks before input delivery.
- `mgo-daemon/src/launch_mac.rs` no longer unconditionally refuses `dispatch_human`; it maps only bounded device-domain actions and uses the same USB source after a runtime-issued grant. A grant is never minted by the private route.
- `mgo-backend-android/src/transport/trust.rs` verifies explicitly configured SDK ADB paths: absolute path, non-symlink executable leaf, owner and mode of the leaf and resolved ancestors, SHA-256 digest, and exact vendor `adb version` build string. The normal production identity remains the fixed `/Library/Android/sdk/platform-tools/adb`; the user SDK path is never discovered through PATH/HOME/MGO_ADB_PATH and must be supplied with explicit `--adb-path`, `--adb-sha256`, and `--adb-version`.

## Private route and shared-contract mapping

Private request fields are `device_id`, `session_id`, `stream_id`, `subscription_id`, `frame_sequence`, `credit_generation`, `transform_generation`, and a bounded device-domain action (`tap` or `swipe`). They map to `FrameSubscriptionKey`, `FrameDeliveryToken.sequence`, `FrameDeliveryToken.credit_generation`, `FrameMetadata.display_transform.generation`, and `ActionPayload`; no second public frame contract is introduced.

The existing shared `SubmitHuman` wire intentionally remains unchanged. It has no frame-generation field. The minimal shared-contract addition, if the interface owner later chooses to make this first-class, would be three optional/required fields on `SubmitHumanRequestWire` (`stream_id`, `subscription_id`, `frame_sequence`, `credit_generation`, `transform_generation`) plus a domain submission binding passed through `SessionRuntime`; this worker did **not** apply that shared diff. The private route instead installs a one-shot generation marker on the daemon adapter and the adapter re-checks the marker against the current provider gate before delivery.

## Offline/fake verification

Host: Darwin 24.6.0 arm64; Rust toolchain from workspace; no Android device was connected or addressed.

Commands and outcomes:

- `cargo test --offline -p mgo-backend-android --lib -- --test-threads=1` — **35 passed, 0 failed**. Includes 9 synthetic ADB trust tests (digest, version, owner, mode, ancestry, executable, symlink, absolute path) and existing Android transport tests.
- `cargo test -p mgo-daemon --bin mgo-daemon frame_tests -- --test-threads=1` — **3 passed, 0 failed**. Tests exact key + sequence + credit-generation + transform-generation gate, non-regressing publish, and transient base64 encoding.
- `cargo test -p mgo-daemon --bin mgo-daemon launch_mac::tests::wire::fake_adb_launch_through_phone_api -- --exact --test-threads=1` — **1 passed, 0 failed** across the existing 25-case fake-ADB parent/child wire matrix. No real ADB or phone was used.
- `cargo check -p mgo-daemon --all-targets` — passed.
- `git diff --check` — passed.

No `just check` was run: the repository gate requires a measured `MGO_TASK_BUDGET_MIB` and single-machine resource preflight; no heavy gate was bypassed. No real phone screen was captured, no install/account/message operation was attempted, and no host GUI or scrcpy path was used.

## Remaining limits

This increment does not establish a named-device result, live mirror latency, foreground effect, physical human operation, AI phone effect, or independent hardware takeover evidence. The daemon-private routes are intentionally not a replacement for the shared API owner’s eventual public route decision; the shared frame contract and frontend seam remain the source of truth.
