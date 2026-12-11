# Real-Device Verification Evidence — C1 (`Android → Android` On-Device Self-Control) + Post-Fix B1 Sanity Check

- **Date**: 2026-12-11
- **Branch**: `feat/v2-real-c1-d10-android-verify`
- **Base Commit SHA**: `bf100f74a67acf7e00afd6e614888911ae83358f`
- **Link Verified**: **`C1`** (Direction C: `Android → Android`, Local Self-Control **`3/7`**, Grand Total **`5/56`**)
- **Mock Mode**: **NO** (`is_mock: false` across on-device daemon, CLI `devices --json`, session, live WebSocket mirror, observe, high-risk approval gate, actions, 0ms preemption, and on-device JSONL audit)
- **Privacy & Safety**: Zero screenshots or free-text payloads persisted to disk or git; zero personal/messaging/payment/account apps touched; only safe reversible system actions (`LaunchApp(com.android.settings)` followed by `Key("Home")` returning cleanly to Home Screen) were executed. All `/data/local/tmp/mgo*`, `android_self_bridge`, `verify_android_ondevice`, and temporary audit logs were deleted and verified absent after teardown.

## 1. Hardware, Cross-Compiled Static Binary & On-Device Environment

| Component | Exact Observed Value |
|---|---|
| Host Build Mac | macOS `15.8.1` (`Build 24H32`, `arm64`, Apple M1) |
| Rust Toolchain | `rustc 1.98.0 (88d9e12ae 2026-08-18)`, `cargo 1.98.0 (797e8a9bc 2026-08-05)`, bundled `rust-lld` |
| ADB | `Android Debug Bridge version 1.0.41 (37.0.1-15733141)` at `/Users/zhanping/Library/Android/sdk/platform-tools/adb` |
| Target Physical Device | **OPPO `PDYM20`** (`OP4E21`), ADB serial **`DEEILVH6XOHQH6FM`** |
| Target OS & Kernel | Android `12` (API `31`, build `PDYM20_11_F.44`), `Linux localhost 4.14.186+ #1 SMP PREEMPT aarch64`, physical `1080×2400` |
| Static On-Device `mgo` Binary | `target/aarch64-unknown-linux-musl/release/mgo` — **`13,514,544` bytes** (`ELF 64-bit LSB executable, ARM aarch64, version 1 (SYSV), statically linked`, zero C/OpenSSL dependencies); `/data/local/tmp/mgo --version` → `mgo 2.0.0-alpha.1` |
| Static On-Device Self-Bridge | `crates/mgo-backends/examples/android_self_bridge.rs` (`2,503,152` bytes static `aarch64` ELF) running under `shell` uid `2000` on loopback `127.0.0.1:17331` (refusing non-loopback), capturing raw RGBA via `/system/bin/screencap` in memory (zero disk writes) and dispatching `/system/bin/input` & `am start -W` |
| Static On-Device Verifier | `crates/mgo-cli/examples/verify_android_ondevice.rs` (`4,360,512` bytes static `aarch64` ELF) executing natively ON the OPPO `PDYM20` CPU |

### Real-Hardware Finding & Fix During C1 Verification
- **Android 12 `screencap -p` 3.02s vs Hardcoded 3s Bridge Timeout (`crates/mgo-backends/src/mobile_self.rs`)**:
  - Benchmarking on physical OPPO `PDYM20` Android 12 showed `/system/bin/screencap -p` (zlib PNG compression of `1080×2400`) took **`3.02s`**, exceeding `AndroidSelfBackend::fetch_rgba_from`'s hardcoded `Duration::from_secs(3)` timeout (while raw RGBA `/system/bin/screencap` took **`0.43s`** — `7×` faster).
  - **Fix**: Raised `AndroidSelfBackend` and `HarmonySelfBackend` screenshot/UI-tree/action bridge I/O timeouts to `MOBILE_BRIDGE_IO_TIMEOUT = Duration::from_secs(10)` (keeping `Health` discovery fast at `500ms`), and implemented raw-RGBA fast capture + in-memory `png::Compression::Fast` encoding in `android_self_bridge.rs` (`observe` RTT **`656 ms`**).

## 2. Reproducible Verification Commands

```bash
# 1. Cross-compile zero-dependency static aarch64 binaries using Rust's bundled rust-lld
rustup target add aarch64-unknown-linux-musl
RUST_LLD="$(rustc --print sysroot)/lib/rustlib/aarch64-apple-darwin/bin/rust-lld"
CARGO_TARGET_AARCH64_UNKNOWN_LINUX_MUSL_LINKER="$RUST_LLD" \
  cargo build --release --target aarch64-unknown-linux-musl -p mgo-cli --bin mgo --example verify_android_ondevice
CARGO_TARGET_AARCH64_UNKNOWN_LINUX_MUSL_LINKER="$RUST_LLD" \
  cargo build --release --target aarch64-unknown-linux-musl -p mgo-backends --example android_self_bridge

# 2. Push to physical Android device and execute native on-device C1 verification
adb -s DEEILVH6XOHQH6FM push target/aarch64-unknown-linux-musl/release/mgo /data/local/tmp/mgo
adb -s DEEILVH6XOHQH6FM push target/aarch64-unknown-linux-musl/release/examples/android_self_bridge /data/local/tmp/android_self_bridge
adb -s DEEILVH6XOHQH6FM push target/aarch64-unknown-linux-musl/release/examples/verify_android_ondevice /data/local/tmp/verify_android_ondevice
adb -s DEEILVH6XOHQH6FM shell '
  chmod +x /data/local/tmp/mgo /data/local/tmp/android_self_bridge /data/local/tmp/verify_android_ondevice
  /data/local/tmp/android_self_bridge --bind 127.0.0.1:17331 &
  MGO_ANDROID_SELF_ADDR=127.0.0.1:17331 /data/local/tmp/mgo daemon \
    --bind 127.0.0.1:17330 --node-name oppo-pdym20-c1 \
    --audit-path /data/local/tmp/mgo-c1-audit.jsonl &
  sleep 1
  /data/local/tmp/mgo --daemon-url http://127.0.0.1:17330 --json devices
  /data/local/tmp/verify_android_ondevice --mode c1 \
    --daemon-url http://127.0.0.1:17330 --audit-path /data/local/tmp/mgo-c1-audit.jsonl
'
```

## 3. Exact Observed On-Device C1 Measurements (`passed: true`, exit `0`)

| Check | Exact Observed Result |
|---|---|
| On-Device Daemon & CLI `devices --json` | `node_id: "node-f5205691"`, `is_mock: false`; discovered `id: "mobile-self:android"`, `target_kind: "local_mobile"`, `platform: "android"`, `state: "ready"`, **`1080×2400`**, `discover_rtt_ms: 1 ms` |
| Session Open (`POST /api/v2/sessions`) | `session_id: "c6ed4fdc-9101-48aa-903c-2319acd2f3c4"`, `is_mock: false` |
| Live Loopback Mirror (`WS /ws/v2/sessions/{id}/mirror`) | `init_received: true`, `codec: "png"`, **`1080×2400`**, `is_mock: false`, `2/2` valid PNG frames (`3,303,577` bytes), `first_frame_ms: 584 ms`, **`mean_lum: 143.0`**, **`non_black_ratio: 1.0`**, honest `last_ts_ms: 1796961522337` |
| Live Observation (`GET /api/v2/sessions/{id}/observe`) | **`1080×2400`**, `captured_at_ms: 1796961522985`, `png_bytes: 3,303,577` (`png_base64_len: 4,404,772`, in-memory only), **`mean_lum: 143.0`**, **`non_black_ratio: 1.0`**, `ui_nodes_count: 2`, RTT **`656 ms`**, `is_mock: false` |
| High-Risk Gate (Unapproved `LaunchApp`) | Unapproved `LaunchApp("com.android.settings")` rejected with **`HTTP 403`** / **`APPROVAL_REQUIRED`** |
| Safe Action 1 — Approved `LaunchApp("com.android.settings")` | `operation_id: 0b40d279-1dc5-49ce-9bf6-1b33106be313`, `deduplicated: false`, `status: "sent"`, **`verified_effect: "confirmed"`**, `before_age_ms: 205`, **`changed_pixels: 2,462,327`**, **`cluster_pixels: 2,451,355`**, `cluster_bbox: [0, 24, 1079, 2379]`, RTT **`2,035 ms`** |
| Idempotency Replay (identical `operation_id`) | **`replay_deduplicated: true`**, `replay_http: 200`, RTT **`1 ms`** (cached `confirmed` verdict returned without re-execution) |
| Safe Action 2 — Return `Key("Home")` | `status: "sent"`, **`verified_effect: "confirmed"`**, `before_age_ms: 55`, **`changed_pixels: 2,462,211`**, **`cluster_pixels: 2,451,245`**, `cluster_bbox: [0, 24, 1079, 2379]`, RTT **`1,697 ms`** (returned cleanly to Home Screen) |
| **0ms Human Preemption** | `POST /human/takeover` (`takeover_rtt_ms: 2 ms`, `owner: "human"`, `fence_epoch: 3`) → immediate AI action rejected in **`2 ms`** with **`HTTP 409`** / **`HUMAN_CONTROL_ACTIVE`** |
| Human Release & AI Restore | `POST /human/release` → `HTTP 200`, `owner: "idle"`; `POST /ai/acquire` → `fence_epoch: 5`; post-release `Key("Home")` → `HTTP 200`, `status: "sent"` |
| Complete Redacted On-Device JSONL Audit | `GET /api/v2/audit`: **`total_entries: 13`**, **`coverage_complete: true`**, `gaps: []`, `all_is_mock_false: true`; `/data/local/tmp/mgo-c1-audit.jsonl` verified **`13` lines**, **`jsonl_redacted: true`** (zero PNG base64 or approval token signature/nonce leaks), then deleted |
| Graceful `SIGTERM` Shutdown | `kill -TERM` drained on-device `mgo daemon` cleanly in **`49 ms`**; `android_self_bridge` shut down cleanly; post-cleanup confirmed zero `/data/local/tmp/mgo*` binaries and zero residual processes |

## 4. Post-Fix B1 (`macOS → Android`) Sanity Check on `bf100f7`

Verified latest `origin/master` (`bf100f7`, including `android.rs` lock/cancel fixes and native `scrcpy 5.0.1` `INJECT_KEYCODE` & `SET_CLIPBOARD`) against physical OPPO `PDYM20` (`DEEILVH6XOHQH6FM`):

| Check | Exact Observed Result |
|---|---|
| Live H.264 Stream (`scrcpy-server 5.0.1`) | `codec: "h264"`, **`1072×2400`**, `is_mock: false`, `ws_first_idr_ms: 7,614 ms`, `h264_packets: { config: 1, idr: 1, delta: 65 }` |
| Approved `LaunchApp("com.android.settings")` | **`verified_effect: "confirmed"`**, `cluster_pixels: 2,448,873` |
| Native `scrcpy 5.0.1` `INJECT_KEYCODE` (`Key("Back")`) | **`verified_effect: "confirmed"`**, `cluster_pixels: 2,477,072` (returned cleanly to Home Screen) |
| Audit & Graceful `SIGTERM` Teardown | `audit_coverage_complete: true` (`5/5`), `SIGTERM` exit code **`0`** in **`21 ms`**, **`0`** leftover `adb forward --list` entries, **`0`** leftover `scrcpy` processes on device |

## 5. Limitations & Boundaries

- This run hardware-verified **`C1 (Android → Android)`** on physical OPPO `PDYM20` (`DEEILVH6XOHQH6FM`, Android 12) using the `shell` uid `2000` loopback self-bridge (`127.0.0.1:17331`) and confirmed no regressions on **`B1 (macOS → Android)`** on `bf100f7`.
- Unprivileged third-party Android APKs without ADB/uid-2000 shell elevation must run the Kotlin `AccessibilityService` (`mobile/android/MgoSelfBridgeService.kt`) with explicit user Accessibility consent; without a running loopback bridge, `AndroidSelfBackend` fails closed (`state: unavailable`).
- Because the static binary targets `aarch64-unknown-linux-musl`, `LinuxDesktopBackend` also registers on-device and honestly fails closed (`DISPLAY not set; headless Linux desktop fails closed`) alongside `mobile-self:android` (`ready`).
