# Real-Device Verification Evidence — B2 (`macOS → iOS`)

- **Date**: 2026-12-10
- **Branch**: `feat/v2-b2-ios-real`
- **Base Commit SHA**: `fb72c0dbb76cdf1c74de308ab6149328a7832ae0`
- **Link Verified**: `B2` (Direction B: `macOS → iOS`, P0 1/4)
- **Mock Mode**: **NO** (`is_mock: false` across health, discovery, session, mirror, observe, action, and audit)
- **Privacy & Safety**: Zero screenshots or free-text payloads persisted to disk; zero messaging/payment/social/email apps opened; only reversible/non-destructive actions (`home`, `volume_up` followed by `volume_down` restore) were executed.

## Hardware & Toolchain Environment

| Component | Exact Observed Value |
|---|---|
| Host OS | macOS `15.8.1` (Build `24H32`, `arm64e`) |
| Rust Toolchain | `rustc 1.98.0 (88d9e12ae 2026-08-18)`, `cargo 1.98.0 (797e8a9bc 2026-08-05)` |
| Xcode / Swift | `Xcode 26.3 (Build 17C529)`, `Apple Swift 6.2.4` |
| Target Device | **iPhone 12 Pro (`iPhone13,3`)**, `詹平的iPhone` |
| Target OS | iOS `18.7.8 (22H352)` |
| Target UDID / CoreDevice ID | `00008101-000D0D9622B9003A` / `0BC313A8-6B18-5A5F-AFD6-2E0EC9B83797` |
| Connection | Wired USB (`xcdevice` `interface: usb`, `available: true`; `devicectl` `pairingState: paired`, `developerModeStatus: enabled`, `ddiServicesAvailable: true`) |
| Video Transport | Clean-room MIT macOS CoreMediaIO (`kCMIOHardwarePropertyAllowScreenCaptureDevices = 1`) + `AVFoundation` + `VideoToolbox` H.264 Annex-B (`crates/mgo-backends/ios_capture/mgo_ios_capture.swift`) |
| Control Transport | Clean-room MIT Apple XCUITest runner (`ios-runner/`) signed with host Apple Development identity, reached directly over macOS `/var/run/usbmuxd` USB mux (port `8187`) |

## Verification Commands & Observed Outcomes

### 1. XCUITest Runner Build, Sign & Launch on Real iPhone 12 Pro
```bash
cd ios-runner
xcodegen generate
xcodebuild build-for-testing \
  -project MgoIosRunner.xcodeproj \
  -scheme MgoRunnerUITests \
  -destination "id=00008101-000D0D9622B9003A" \
  DEVELOPMENT_TEAM=<TEAM_ID> \
  MGO_HOST_BUNDLE_ID=com.zhpigh.mgo.iosrunner.host \
  MGO_RUNNER_BUNDLE_ID=com.zhpigh.mgo.iosrunner.uitests \
  -allowProvisioningUpdates \
  -derivedDataPath /tmp/mgo-ios-runner-dd
xcodebuild test-without-building \
  -project MgoIosRunner.xcodeproj \
  -scheme MgoRunnerUITests \
  -destination "id=00008101-000D0D9622B9003A" \
  -derivedDataPath /tmp/mgo-ios-runner-dd \
  -only-testing:MgoRunnerUITests/MgoRunnerServerTests/testRunMgoControlServer
```
- **Outcome**: `** TEST BUILD SUCCEEDED **` (22s). Runner started on iPhone 12 Pro and answered `GET /health` with `HTTP/1.1 200 OK` over both `/var/run/usbmuxd` (`DeviceID=32 -> port 8187`) and CoreDevice IPv6 tunnel:
  `{"ok":true,"runner":"mgo-ios-xcuitest","version":"0.1.0","screen_points":{"width":390,"height":844},"screen_pixels":{"width":1170,"height":2532},"scale":3,"active_bundle_id":"com.apple.springboard"}`.

### 2. Live Discovery (`mgo doctor --json` & `GET /api/v2/devices`)
```bash
./target/debug/mgo doctor --json
./target/debug/mgo daemon --bind 127.0.0.1:17325
```
- **With XCUITest runner active**:
  - `ios_devices_total: 1`, `ios_devices_ready: 1`, `ios_devices_control_ready: 1`
  - Device: `id: "ios:00008101-000D0D9622B9003A"`, `name: "詹平的iPhone"`, `platform: "ios"`, `target_kind: "attached_phone"`, `state: "ready"`, `is_mock: false`, `width: 1170`, `height: 2532`
  - Capabilities: `video_stream: true`, `screenshot_rgba: true`, `ui_tree: true`, `touch: true`, `pointer: true`, `keyboard: true`, `text_input: true`, `launch_app: true`, `human_preemption: true`
  - Detail: `"USB CoreMediaIO live video + Apple XCUITest runner connected (390x844pt @3x)"`
- **Fail-Closed Verification (after stopping XCUITest runner)**:
  - `ios_devices_total: 1`, `ios_devices_ready: 1`, `ios_devices_control_ready: 0`
  - Capabilities dynamically downgraded to `video_stream: true`, `screenshot_rgba: true`, `ui_tree: false`, `touch: false`, `pointer: false`, `keyboard: false`, `text_input: false`, `launch_app: false`, `human_preemption: true`
  - Detail: `"USB CoreMediaIO live video ready; Apple XCUITest control runner not connected (control fails closed)"`

### 3. Real-Time USB Mirror (`WS /ws/v2/sessions/{id}/mirror`) & Observation (`GET /api/v2/sessions/{id}/observe`)
- **WebSocket `init`**: `codec: "h264"`, `width: 1170`, `height: 2532`, `is_mock: false`, `device_id: "ios:00008101-000D0D9622B9003A"`.
- **Live H.264 Annex-B Stream**: Received `kind=1` SPS/PPS (2 packets, 24 bytes), `kind=2` IDR keyframe (195,980 bytes), `kind=3` delta frames (15 frames sampled, ~4,869 bytes each).
- **Measured End-to-End Frame Delivery Latency**: `p50 = 1 ms`, `p95 = 14 ms` (`16` samples).
- **Raw CoreMediaIO Capture Probe**: 197 native `1170×2532` (`2vuy`) frames in ~3.4s (~58 FPS, 0 dropped).
- **Observe Snapshot**: `1170×2532` PNG (`3,947,789` bytes in-memory only), `ui_nodes: 12`, `captured_at_ms: 1796918283005`, `is_mock: false`.

### 4. Human Input + 0ms Human Preemption + AI MCP Control + Idempotency + Audit
- **AI Lease Acquire**: `POST /api/v2/sessions/{id}/ai/acquire` → `fence_epoch = 2`.
- **Human Input + 0ms Preemption**: `POST /api/v2/sessions/{id}/human/input` (`{"type":"key_press","key":"home"}`) injected to iPhone via XCUITest runner (`483.4 ms` round-trip) → owner immediately transitioned to `human`, `fence_epoch = 3`.
- **Preempted AI Rejection**: Immediate `POST /api/v2/sessions/{id}/ai/action` with stale AI lease/fence → rejected with **`HTTP 409 Conflict` / `HUMAN_CONTROL_ACTIVE`** (`not_sent:HumanControlActive`).
- **Human Release**: `POST /api/v2/sessions/{id}/human/release` → `owner: idle`, `fence_epoch = 4`.
- **12-Tool MCP Control (`mgo --daemon-url http://127.0.0.1:17325 mcp`)**:
  - `mgo_ai_acquire` → `fence_epoch = 5`.
  - `mgo_action` (`key: volume_up`, `operation_id: ce2f67f5-737c-43da-ac43-3be27381f015`) → `status: "sent"`, `verified_effect: "confirmed"`, `changed_pixels: 7406`, `cluster_pixels: 5170`, `cluster_bbox: [1022, 1066, 1146, 1181]`, `deduplicated: false`.
  - Replay with identical `operation_id` → `deduplicated: true`, returned cached `Confirmed` verdict without re-executing.
  - Reversible restore `mgo_action` (`key: volume_down`, `operation_id: 65f6af24-ef09-43fe-9a7e-22585606c0ff`) → `status: "sent"`, `verified_effect: "confirmed"`, `changed_pixels: 2055`, `cluster_pixels: 207`, `cluster_bbox: [1107, 1074, 1143, 1153]`.
- **Redacted Audit Completeness**: `mgo_audit` returned `10/10` entries (`seq=1..10`), `coverage_complete: true`, `gaps: []`, `is_mock: false` on every entry.

### 5. Post-Review Security & Reliability Hardening Re-Verification (2026-12-11)
Re-built and re-verified on the same connected **iPhone 12 Pro (`00008101-000D0D9622B9003A`, iOS `18.7.8`)** after hardening `MgoRunnerServer.swift` and `crates/mgo-backends/src/ios.rs`:
- **Loopback-Only Binding (`127.0.0.1:8187`)**: Runner logged `MGO_IOS_RUNNER_READY loopback=127.0.0.1 port=8187` and answered `GET /health` with `HTTP/1.1 200 OK` over `/var/run/usbmuxd`.
- **Non-Loopback Refused**: Direct TCP connect to the non-loopback CoreDevice IPv6 tunnel (`[fdd9:be0c:98ff::1]:8187`) failed immediately with `ConnectionRefusedError: [Errno 61] Connection refused` (Wi-Fi/LAN/non-loopback exposure eliminated).
- **Strict Bounded Request Parsing**: Negative `Content-Length: -5` returned `HTTP/1.1 400 Bad Request {"ok":false,"error":"invalid_content_length"}`; oversized `Content-Length: 9999999` returned `HTTP/1.1 413 Payload Too Large {"ok":false,"error":"payload_too_large"}`; per-connection 5s read timeout cancels idle clients.
- **Race-Free `tokio::sync::watch` & Stream Re-Verify**: Live H.264 mirror delivered `1170×2532` (`p50 = 1 ms`, `p95 = 2 ms`), `observe` returned `1170×2532` (`12` AX nodes, `is_mock: false`), human `home` input preempted AI (`fence 2 -> 3`, blocked with `409 HUMAN_CONTROL_ACTIVE`), and 12-tool MCP executed reversible `volume_up` (`ambiguous`)/`volume_down` (`confirmed`) with `deduplicated: true` and `10/10` `coverage_complete: true` audit.

## Limitations & Boundaries

- **USB + macOS Required for B2**: CoreMediaIO USB screen capture and `/var/run/usbmuxd` are macOS-only (`#[cfg(target_os = "macos")]`). Non-macOS hosts (`B6`, `B8`) continue to fail closed locally (or route through `RemotePeerBackend`).
- **XCUITest Signing & Developer Mode**: Device-level control (`touch`, `swipe`, `key`, `text`, `launch_app`, `ui_tree`) requires iOS Developer Mode enabled and a locally signed `ios-runner` XCUITest build (`xcodebuild test-without-building`). Without the runner attached, `IosBackend` serves live USB video & observation only and fails closed for all control mutations.
- **Unverified Platforms**: Only `B2 (macOS → iOS)` was hardware-verified in this evidence log. Android, HarmonyOS, Windows, Linux, iOS self-control (`C2`), and cross-device mesh (`D*`) remain unverified by this run.
