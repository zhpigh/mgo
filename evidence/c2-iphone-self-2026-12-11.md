# Real-Device Verification Evidence — C2 (`iOS → iOS` On-Device Self-Control)

- **Date**: 2026-12-11
- **Branch**: `feat/v2-real-c2-d2-verify`
- **Base Commit SHA**: `a63dd05a9edb257378a57fe860242a6bb063b0f3`
- **Link Verified**: **`C2`** (Direction C: `iOS → iOS`, Local Self-Control `2/7`, Grand Total `3/56`)
- **Mock Mode**: **NO** (`is_mock: false` across embedded node, discovery, session, live WebSocket mirror, observe, actions, preemption, and on-device JSONL audit)
- **Privacy & Safety**: Zero screenshots or free-text payloads persisted to disk or git; zero private/messaging/payment/account apps touched; only safe reversible system actions (`LaunchApp(com.apple.Preferences)` followed by `Home` returning cleanly to SpringBoard Home Screen) were executed. Temporary on-device JSONL audit file deleted before exit.

## 1. Hardware, Toolchain & Signed Binary Environment

| Component | Exact Observed Value |
|---|---|
| Host Build Mac | macOS `15.8.1` (`Build 24H32`, `arm64`) |
| Rust Toolchain | `rustc 1.98.0 (88d9e12ae 2026-08-18)`, `cargo 1.98.0 (797e8a9bc 2026-08-05)` |
| Xcode / Swift | `Xcode 26.3 (Build 17C529)`, `Apple Swift 6.2.4` |
| Target Physical Device | **iPhone 12 Pro (`iPhone13,3`)**, `詹平的iPhone` |
| Target OS | iOS `18.7.8` |
| Target UDID / CoreDevice ID | `00008101-000D0D9622B9003A` / `0BC313A8-6B18-5A5F-AFD6-2E0EC9B83797` |
| Rust iOS Static Library | `target/aarch64-apple-ios/release/libmgo_mobile_ffi.a` — `37,717,960` bytes (`current ar archive`, `lipo -info`: `Non-fat file: ... is architecture: arm64`) |
| Signed On-Device iOS App | `MgoApp.app/MgoApp` — `8.5 MB` (`Mach-O 64-bit executable arm64`), statically linked against `libmgo_mobile_ffi.a` (`-Wl,-dead_strip`; `otool -L` confirmed zero non-system dylibs), signed with Apple Development Team `356AA8M2D4` (`com.zhpigh.mgo.iosrunner.host`) |
| On-Device Control Loopback | Clean-room MIT `MgoRunnerServer` XCUITest loopback bridge (`http://127.0.0.1:8187`, Developer Mode / non-App-Store boundary), running untouched alongside `MgoApp` |

### Real-Hardware Build Fix Discovered During Deployment
- `mobile/ios/MgoApp/project.yml` previously passed `-lmgo_mobile_ffi`, which caused Apple `ld` to link dynamically against the sibling `target/aarch64-apple-ios/release/deps/libmgo_mobile_ffi.dylib` (embedding a macOS host path that fails on physical iOS devices). Updated `OTHER_LDFLAGS` to link `$(SRCROOT)/../../../target/aarch64-apple-ios/release/libmgo_mobile_ffi.a` directly with `-Wl,-dead_strip`, verified via `otool -L` to link only iOS system frameworks.
- **Note on Free Apple Development Team Slot**: The connected iPhone 12 Pro was at the 3-app free Apple Development team limit (`MgoRunnerUITests-Runner`, `Poki`, and unused/not-running `WebDriverAgentRunner-Runner`). Removed only the idle `com.zhanping.wda.runner.xctrunner` test runner to install `MgoApp.app`; `MgoRunnerUITests-Runner` (`PID 4784`), `Poki`, `mgo daemon :17320`, and `mgo-desktop` were completely untouched.

## 2. Reproducible Verification Commands

```bash
# 1. Build real arm64 iOS static library
cargo build --release --target aarch64-apple-ios -p mgo-mobile-ffi
file target/aarch64-apple-ios/release/libmgo_mobile_ffi.a
lipo -info target/aarch64-apple-ios/release/libmgo_mobile_ffi.a

# 2. Generate, sign & install MgoApp on the physical iPhone 12 Pro
cd mobile/ios/MgoApp
xcodegen generate
xcodebuild build \
  -project MgoApp.xcodeproj -scheme MgoApp -configuration Release \
  -destination "id=00008101-000D0D9622B9003A" \
  DEVELOPMENT_TEAM=356AA8M2D4 \
  MGO_APP_BUNDLE_ID=com.zhpigh.mgo.iosrunner.host \
  -derivedDataPath /tmp/mgo-ios-app-dd
xcrun devicectl device install app \
  --device 0BC313A8-6B18-5A5F-AFD6-2E0EC9B83797 \
  /tmp/mgo-ios-app-dd/Build/Products/Release-iphoneos/MgoApp.app

# 3. Execute genuine on-device C2 self-control verification directly on the iPhone 12 Pro
xcrun devicectl device process launch \
  --device 0BC313A8-6B18-5A5F-AFD6-2E0EC9B83797 \
  --terminate-existing --console \
  -e '{"MGO_IOS_VERIFY_MODE":"c2","MGO_IOS_SELF_URL":"http://127.0.0.1:8187"}' \
  com.zhpigh.mgo.iosrunner.host
```

## 3. Exact Observed On-Device Measurements (`passed: true`, exit `0`)

| Check | Exact Observed Result |
|---|---|
| Embedded Loopback Engine | `mgo_mobile_start` started loopback `mgo-daemon` inside the iPhone 12 Pro process on `http://127.0.0.1:51519` (`is_mock: false`) |
| Device Discovery (C-ABI `mgo_mobile_discover_peers_json`) | `id: "mobile-self:ios"`, `target_kind: "local_mobile"`, `platform: "ios"`, `state: "ready"`, `is_mock: false`, `width: 1170`, `height: 2532`, RTT **`10 ms`** |
| Session Open (`POST /api/v2/sessions`) | `HTTP 201 Created`, `session_id: "9a44920e-1422-49f3-a98b-b5e18dd19491"`, `is_mock: false` |
| Live Loopback Mirror (`WS /ws/v2/sessions/{id}/mirror`) | `init_received: true`, `codec: "png"`, `1170×2532`, `is_mock: false`, `2/2` valid PNG frames (`363,894` bytes), `first_frame_ms: 229 ms` |
| Live Observation (`GET /api/v2/sessions/{id}/observe`) | `1170×2532`, `captured_at_ms: 1796932541392`, `png_base64_len: 340,412` (in-memory only), `ui_nodes: 5`, RTT **`284 ms`**, `is_mock: false` |
| Safe Action 1 — `LaunchApp(com.apple.Preferences)` (C-ABI `mgo_mobile_send_action_json`) | `status: "sent"`, **`verified_effect: "confirmed"`**, `changed_pixels: 1,252,171`, `cluster_pixels: 435,261`, `cluster_bbox: [524, 1301, 1169, 2083]`, `deduplicated: false`, RTT **`513 ms`** |
| Idempotency Replay (identical `operation_id`) | **`replay_deduplicated: true`** (cached `Confirmed` verdict returned without re-execution) |
| Post-Launch Settings Observe | `HTTP 200`, `ui_nodes: 4` |
| Safe Action 2 — Return `Home` (C-ABI shorthand `{"kind":"home"}`) | `status: "sent"`, **`verified_effect: "confirmed"`**, `changed_pixels: 2,388,075`, `cluster_pixels: 2,333,841`, `cluster_bbox: [0, 24, 1169, 2511]`, RTT **`988 ms`** |
| 0ms Human Preemption (C-ABI `mgo_mobile_human_takeover_json`) | Takeover RTT **`1 ms`**, `owner: "human"`, `fence_epoch: 3`; immediate AI action rejected with **`HTTP 409`** / **`HUMAN_CONTROL_ACTIVE`** (`blocked_rtt_ms: 4 ms`) on both loopback REST and C-ABI (`blocked_ffi_code: "HUMAN_CONTROL_ACTIVE"`) |
| Human Release & AI Restore | `POST /human/release` → `HTTP 200`, `owner: "idle"`; `POST /ai/acquire` → `HTTP 200`; post-release `Home` → `status: "sent"` (`post_release_home_ok: true`) |
| Redacted On-Device JSONL Audit | `GET /api/v2/audit`: **`total_entries: 12`**, **`coverage_complete: true`**, `gaps_count: 0`, `all_is_mock_false: true`; on-device temp JSONL file verified `12` lines matching API, zero PNG base64 leaks (`jsonl_no_png_leak: true`), then deleted |

## 4. On-Device Harness Surfaces Verified & Honest iOS Sandbox Boundary

- **Verified On-Device Surfaces (all executing inside the physical iPhone 12 Pro process)**:
  1. **C-ABI FFI (`crates/mgo-mobile-ffi/include/mgo_mobile.h`)**: `mgo_mobile_start`, `mgo_mobile_base_url`, `mgo_mobile_discover_peers_json`, `mgo_mobile_send_action_json` (both full `AiActionRequest` and shorthand `Action`), `mgo_mobile_human_takeover_json`, `mgo_mobile_string_free`, `mgo_mobile_stop`.
  2. **Loopback REST v2 API**: `http://127.0.0.1:<port>/api/v2/{sessions,observe,ai/acquire,ai/action,human/release,audit}`.
  3. **Loopback Live Mirror WebSocket**: `ws://127.0.0.1:<port>/ws/v2/sessions/{id}/mirror` (13-byte binary header + PNG frame delivery).
  4. **Native iOS Swift Driver (`mobile/ios/MgoApp/MgoVerifyDriver.swift`)**: automated Swift harness driving the embedded Rust core directly on iOS 18.
- **Honest iOS Sandbox Boundaries**:
  - **No Subprocess Spawning on iOS**: Unlike desktop OSes (`macOS`/`Windows`/`Linux`), iOS sandboxing forbids spawning standalone CLI/MCP/shell child processes (`mgo mcp`, `mgo --json`, `bash`) inside an iOS app bundle; on-device AI harnesses on iOS integrate via the verified C-ABI FFI and loopback REST/WebSocket contract.
  - **Developer Mode / XCUITest Boundary**: `IosSelfBackend` (`mobile-self:ios`) requires iOS Developer Mode and the locally signed MIT `MgoRunnerServer` XCUITest loopback bridge on `127.0.0.1:8187`. Without it, `IosSelfBackend` fails closed (`state: unavailable`).
