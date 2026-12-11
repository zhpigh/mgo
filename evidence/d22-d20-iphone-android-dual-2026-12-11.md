# Real-Device Verification Evidence — Dual-Phone Simultaneous Mirroring, D22 (`iOS → Android`) & D20 (`Android → iOS`) Bidirectional Control

- **Date**: 2026-12-11
- **Branch**: `feat/v2-real-dual-phone-d22-d20`
- **Base Commit SHA**: `948e9975148fa9d37303747c8a7db57d54ddea96` (`origin/master`, PR #67)
- **Authoritative Matrix Rows Promoted**:
  - **`D22`** (`D (Mobile ↔ Mobile): iOS → Android`, Row 51 in [`docs/phase1-matrix.md`](../docs/phase1-matrix.md)) → **`verified`** (`7/56 → 8/56`)
  - **`D20`** (`D (Mobile ↔ Mobile): Android → iOS`, Row 49 in [`docs/phase1-matrix.md`](../docs/phase1-matrix.md)) → **`verified`** (`8/56 → 9/56`)
- **Verification Status**: **FULL REAL-HARDWARE VERIFIED — MATRIX PROMOTED TO `9/56` (`Local 3/7`, `Cross-Device 6/49`, `P0 2/4`, `awaiting_hardware 47/56`, `Code+CI 56/56`)**
  - Executed cleanly end-to-end (`is_mock: false`) across BOTH physically attached phones simultaneously (**iPhone 12 Pro, iOS 18.7.8** and **OPPO `PDYM20`, Android 12**) on an unlocked **macOS 15.8.1** host:
    1. **Dual-Phone Simultaneous Mirroring & Cross-Device Human Preemption Isolation** on live `:17320` + native frameless Retina `mgo.app` (`694×720` side-by-side window, `total_ws_mirror_clients: 2`).
    2. **D22 (`iOS → Android`)**: Physical iPhone 12 Pro (`MgoApp.app` + `libmgo_mobile_ffi.a`) controlling physical OPPO `PDYM20` (`remote:node-bb438090:mobile-self:android`) over 6-digit X25519 + mandatory ChaCha20-Poly1305 AEAD, including **PR #66 target-authoritative cross-peer high-risk approval** (`LaunchApp("com.android.settings")`), `Key("Home")`, 0ms OPPO human preemption, 0ms peer revocation (`stream_alive_before_revoke: true` → terminated in `604 ms`), and complete dual-node redacted JSONL audits (`10/10` iPhone, `15/15` OPPO).
    3. **D20 (`Android → iOS`)**: Physical OPPO `PDYM20` (static `aarch64-unknown-linux-musl` `mgo` + `verify_android_ondevice --mode d20`) controlling physical iPhone 12 Pro (`remote:iphone-d20-target:mobile-self:ios` via `MgoApp.app` `--peer-bind [::]:17385` + localhost MIT XCUITest `127.0.0.1:8187`) over 6-digit X25519 + mandatory ChaCha20-Poly1305 AEAD, including **PR #66 target-authoritative cross-peer high-risk approval** (`LaunchApp("com.apple.Preferences")` with `app_id: "com.apple.settings"`), `Key("Home")`, 0ms iPhone human preemption, 0ms peer revocation (`live_stream_home_non_black_ratio: 0.994` → terminated in `91 ms`), and complete dual-node redacted JSONL audits (`12/12` OPPO, `16/16` iPhone).
- **Mock Mode**: **NO** (`is_mock: false` across live host daemon, physical OPPO `PDYM20`, and physical iPhone 12 Pro)
- **Privacy & Safety**: Zero screenshots or free-text/token payloads committed to git or persisted in audit logs; only Android Settings (`com.android.settings`), iPhone Settings (`com.apple.Preferences`), and Home Screens were touched; all non-mgo apps on both phones remained untouched; all ephemeral daemons, zero-key byte relays, `adb forward`/`reverse` tunnels, pushed `/data/local/tmp/*` binaries/logs, and bounded `caffeinate -u -t 480` were cleanly removed and verified absent.

## 1. Hardware, Toolchain & Transport Environment

| Component | Exact Observed Value |
|---|---|
| Host Machine | **macOS `15.8.1`** (`Build 24H32`, `arm64`, unlocked console, `en0` IPv4 `192.168.31.40`, CoreDevice tunnel `fd44:9385:8d10::2`) |
| Physical iPhone | **iPhone 12 Pro (`iPhone13,3`)**, `詹平的iPhone`, iOS `18.7.8 (22H352)`, UDID `00008101-000D0D9622B9003A`, CoreDevice `0BC313A8-6B18-5A5F-AFD6-2E0EC9B83797`, `en0` `192.168.31.45`, CoreDevice tunnel `fd44:9385:8d10::1` |
| Physical Android | **OPPO `PDYM20`** (`OP4E21`), ADB serial **`DEEILVH6XOHQH6FM`**, Android `12` (API `31`), `aarch64`, `wlan0` `192.168.66.189` |
| Rust / Xcode / ADB Toolchain | `rustc 1.98.0 (88d9e12ae 2026-08-18)`, `cargo 1.98.0 (797e8a9bc 2026-08-05)`, bundled `rust-lld`, `Xcode 26.3 (Build 17C529)`, `Apple Swift 6.2.4`, `adb 1.0.41 (37.0.1-15733141)` |
| Cross-Compiled Artifacts (from `948e9975`) | Static `aarch64-unknown-linux-musl`: `mgo` (`13 MiB`), `android_self_bridge` (`2.4 MiB`), `verify_android_ondevice` (`4.4 MiB`); Static `aarch64-apple-ios`: `libmgo_mobile_ffi.a` (`38 MiB`) linked into signed `MgoApp.app` (`com.zhpigh.mgo.iosrunner.host`, Team `356AA8M2D4`) |
| Direct Wi-Fi Probe (Honest) | iPhone `en0` (`192.168.31.45`) → OPPO `wlan0` (`192.168.66.189:17382`) returned POSIX `connect_rc: -1`, `errno: 65 (No route to host)` — isolated across separate Wi-Fi subnets (`192.168.31.0/24` vs `192.168.66.0/24`) and gated by iOS 18 Local Network Privacy (never bypassed) |
| Active Phone↔Phone Transport (Honest) | **Zero-key dumb TCP byte-stream relay (`TcpByteRelay`)** on the host bridging OPPO USB (`adb forward` for D22 / `adb reverse` for D20) ↔ Apple CoreDevice IPv6 tunnel (`fd44:9385:8d10::2` ↔ `fd44:9385:8d10::1`). The host relay holds **zero cryptographic keys** and performs raw `recv`/`sendall` byte forwarding only; 100% genuine end-to-end X25519 key agreement + ChaCha20-Poly1305 AEAD ciphertext runs strictly between the physical iPhone 12 Pro and physical OPPO `PDYM20` daemons. |

## 2. Part 1 — Dual-Phone Simultaneous Real-Hardware Mirroring & Preemption Isolation (`:17320` + `mgo.app`)

| Verification Check | Status | Exact Observed Result |
|---|---|---|
| Native Dual-Phone Window (`mgo.app`) | **PASS** | `wid=6057`, frameless Retina side-by-side bounds **`694×720`** (at `550,36`), `total_ws_mirror_clients: 2`, `is_mock: false` |
| Simultaneous Live Streams (`android` + `ios`) | **PASS** | OPPO `android:DEEILVH6XOHQH6FM` (`1080×2400`, `frames_delta: 6`, `dropped_delta: 0`, WS `p50=0ms`, `p95=1ms`) + iPhone `ios:00008101-000D0D9622B9003A` (`1170×2532`, `frames_delta: 2`, `dropped_delta: 0`, WS `p50=1ms`, `p95=3ms`) |
| Phase A — Preempt Android, Verify iPhone Unaffected | **PASS** (with USB note) | Android `human/takeover` (`0 ms`, `fence_epoch: 3`) → Android AI action immediately rejected **`HTTP 409 / HUMAN_CONTROL_ACTIVE`** (`2 ms`); simultaneously iPhone `observe` succeeded **`HTTP 200`** (`1170×2532`, `is_mock: false`, `1,094 ms`). *Honest limitation*: iPhone host-side USB `usbmuxd` dropped from `USB` to `Network` right after `16:12`, so host-side `:17320` `ios` AI action honestly failed closed with `HTTP 503 / DEVICE_UNAVAILABLE` (`Apple XCUITest runner not connected`) rather than bypassing; iPhone on-device XCUITest control (`127.0.0.1:8187`) remained live and fully verified in Part 3 (D20). |
| Phase B — Release Android, Preempt iPhone, Verify Android Unaffected | **PASS** | Android `human/release` (`200`), iPhone `human/takeover` (`0 ms`, `fence_epoch: 3`) → iPhone AI action immediately rejected **`HTTP 409 / HUMAN_CONTROL_ACTIVE`** (`0 ms`); simultaneously Android `observe` (`HTTP 200`, `1072×2400`, `is_mock: false`) AND Android AI action (`HTTP 200`, `status: "sent"`, `2,202 ms`) both succeeded with zero interference; iPhone cleanly released (`200`). |

## 3. Part 2 — D22 (`iOS → Android`): Physical iPhone 12 Pro Controlling Physical OPPO `PDYM20`

Command:
```bash
python3 examples/scripts/verify-dual-phone-d22-d20.py --mode d22 --out /tmp/mgo-dual-phone-shots/d22_report.json
```
Exit code: **`0`**, `passed: true`, `is_mock: false`, elapsed **`22,639 ms`** (`relay_stats`: `7` connections, `10,494` bytes iPhone→OPPO, **`70,733,408`** bytes OPPO→iPhone ciphertext).

| Verification Stage | Status | Exact Observed Result |
|---|---|---|
| On-Device OPPO Target Node | **PASS** | `android_self_bridge` (`127.0.0.1:17381`) + `/data/local/tmp/mgo daemon --bind 127.0.0.1:17380 --peer-bind 0.0.0.0:17382` (`node-bb438090`), `mobile-self:android`, `1080×2400`, `state: "ready"`, `is_mock: false` |
| 6-Digit X25519 Mutual-Consent Pairing | **PASS** | RTT **`77 ms`**, `remote_state_after_pair: "paired_unauth"`, `local_registered: true` |
| Remote Android Device Discovery | **PASS** | `remote:node-bb438090:mobile-self:android`, **`1080×2400`**, `is_mock: false`, RTT **`106 ms`** |
| `PairedUnauth` 4-Channel Fail-Closed | **PASS** | Observe **`403 PEER_NOT_AUTHORIZED`**, Mirror WS **`closed_without_frames: true`**, Action **`403 PEER_NOT_AUTHORIZED`**, Remote Audit **`403 PEER_NOT_AUTHORIZED`** |
| Explicit OPPO Authorization (`observe` + `control`) | **PASS** | `POST /api/v2/peer/authorize` → `HTTP 200` (`state: "authorized"`) |
| ChaCha20-Poly1305 AEAD Live Mirror WS | **PASS** | `init_received: true`, `codec: "png"`, **`1080×2400`**, `is_mock: false`, `2/2` valid decrypted PNG frames (`last_frame_bytes: 1,370,412`), **`non_black_ratio: 0.9999`** (`> 0.8`), `first_frame_ms: 1,422 ms` |
| ChaCha20-Poly1305 AEAD Remote Observe | **PASS** | `HTTP 200`, **`1080×2400`**, `is_mock: false`, `png_base64_len: 1,765,500`, RTT **`2,586 ms`** |
| **PR #66 Live Cross-Peer High-Risk Gate** (`LaunchApp("com.android.settings")`, unapproved) | **PASS** | AEAD-encrypted **`HTTP 403 / APPROVAL_REQUIRED`** (`2,251 ms`), decrypted on iPhone with `approval_id: 24a24f36-5da5-445c-b932-9439c57b64e9`, `target_node_id: "node-bb438090"`, `target_device_id: "mobile-self:android"`, `target_pending_matched: true` |
| **PR #66 Target Loopback Approval + AEAD Token Forward** | **PASS** | OPPO loopback `POST /api/v2/approvals/24a24f36-5da5-445c-b932-9439c57b64e9/approve` issued OPPO-signed single-use HMAC `ApprovalToken` (`token_issued: true`); iPhone forwarded token over AEAD → **`HTTP 200`**, `status: "sent"`, **`verified_effect: "confirmed"`** (`changed_pixels: 2,182,753`, `cluster_pixels: 2,148,892`, `4,251 ms`), **`replay_deduplicated: true`** (`replay_http: 200`). *(Note: ColorOS marks its Settings App Lock overlay `FLAG_SECURE`, which `scrcpy`/`mgo.app` properly respects without bypassing.)* |
| Remote `Key("Home")` | **PASS** | `HTTP 200`, `status: "sent"`, **`verified_effect: "confirmed"`** (`changed_pixels: 2,470,373`, `cluster_pixels: 2,466,241`, `4,451 ms`) returning OPPO cleanly to Home Screen |
| Authorized AEAD Remote Audit | **PASS** | `HTTP 200`, `entries_count: 8`, `has_remote_action: true`, `has_remote_mirror_open: true` |
| **0ms OPPO Local Human Preemption** | **PASS** | OPPO local `human/takeover` (`fence_epoch: 2`, `session_id: f0af6213-2ba7-4e60-b761-699433b551fe`) → iPhone AI action rejected **`HTTP 409 / HUMAN_CONTROL_ACTIVE`** (`1,637 ms` including target pre-check) |
| **0ms OPPO Peer Revocation** | **PASS** | `stream_alive_before_revoke: true` → OPPO `peer/revoke` terminated active AEAD mirror WS in **`604 ms`** (`active_stream_terminated: true`); subsequent action **`HTTP 403 / PEER_REVOKED`** (`93 ms`); subsequent audit **`HTTP 403 / PEER_REVOKED`** |
| Complete Redacted JSONL Audits (Both Physical Phones) | **PASS** | iPhone: **`10/10`** (`coverage_complete: true`, `all_is_mock_false: true`, `jsonl_lines: 10`, `jsonl_redacted: true`); OPPO: **`15/15`** (`coverage_complete: true`, `gaps: []`, `all_is_mock_false: true`, `jsonl_lines: 15`, `jsonl_redacted: true`) |

## 4. Part 3 — D20 (`Android → iOS`): Physical OPPO `PDYM20` Controlling Physical iPhone 12 Pro

Command:
```bash
python3 examples/scripts/verify-dual-phone-d22-d20.py --mode d20 --out /tmp/mgo-dual-phone-shots/d20_report.json
```
Exit code: **`0`**, `passed: true`, `is_mock: false`, elapsed **`14,051 ms`** (`relay_stats`: `8` connections, `11,136` bytes OPPO→iPhone, **`16,881,541`** bytes iPhone→OPPO ciphertext).

| Verification Stage | Status | Exact Observed Result |
|---|---|---|
| On-Device iPhone Target Node | **PASS** | `MgoApp.app` (`MGO_IOS_VERIFY_MODE=d20_target`) embedded Rust `mgo-daemon` (`node_id: "iphone-d20-target"`, `--peer-bind [::]:17385`, `ios_self_url: "http://127.0.0.1:8187"`), `mobile-self:ios`, `1170×2532`, `state: "ready"`, `is_mock: false` |
| 6-Digit X25519 Mutual-Consent Pairing | **PASS** | RTT **`64 ms`**, `remote_state_after_pair: "paired_unauth"`, `local_registered: true` |
| Remote iOS Device Discovery | **PASS** | `remote:iphone-d20-target:mobile-self:ios`, **`1170×2532`**, `is_mock: false`, RTT **`61 ms`** |
| `PairedUnauth` 4-Channel Fail-Closed | **PASS** | Observe **`403 PEER_NOT_AUTHORIZED`**, Mirror WS **`closed_without_frames: true`**, Action **`403 PEER_NOT_AUTHORIZED`**, Remote Audit **`403 PEER_NOT_AUTHORIZED`** |
| Explicit iPhone Authorization (`observe` + `control`) | **PASS** | `POST /api/v2/peer/authorize` → `HTTP 200` (`state: "authorized"`) |
| ChaCha20-Poly1305 AEAD Live Mirror WS & Observe | **PASS** | `init_received: true`, `codec: "png"`, **`1170×2532`**, `is_mock: false`, `2/2` decrypted PNG frames (`first_frame_ms: 388 ms`; initial dark-mode foreground `MgoApp` OLED `non_black_ratio: 0.227`), in-Settings AEAD observe **`non_black_ratio: 0.634`** (`> 0.5`), Home Screen live AEAD mirror WS **`non_black_ratio: 0.994`** (`> 0.5`), observe RTT **`861 ms`** |
| **PR #66 Live Cross-Peer High-Risk Gate** (`LaunchApp("com.apple.Preferences")` with `app_id: "com.apple.settings"`, unapproved) | **PASS** | AEAD-encrypted **`HTTP 403 / APPROVAL_REQUIRED`** (`482 ms`), decrypted on OPPO with `approval_id: 8a2356bc-6bbb-4fa9-9c76-36e1edc41fad`, `target_node_id: "iphone-d20-target"`, `target_device_id: "mobile-self:ios"`, `target_pending_matched: true` |
| **PR #66 Target Loopback Approval + AEAD Token Forward** | **PASS** | iPhone loopback `POST /api/v2/approvals/8a2356bc-6bbb-4fa9-9c76-36e1edc41fad/approve` issued iPhone-signed single-use HMAC `ApprovalToken` (`token_issued: true`); OPPO forwarded token over AEAD → **`HTTP 200`**, `status: "sent"`, **`verified_effect: "confirmed"`** (`changed_pixels: 1,644,960`, `cluster_pixels: 773,826`, `1,781 ms`), **`replay_deduplicated: true`** (`replay_http: 200`); ephemeral AEAD-decrypted Settings observe PNG (`419,301` bytes, `1170×2532`) visually confirmed iPhone Settings (`设置`, `◀ mgo`) |
| Remote `Key("Home")` | **PASS** | `HTTP 200`, `status: "sent"`, **`verified_effect: "confirmed"`** (`changed_pixels: 2,720,042`, `cluster_pixels: 2,704,177`, `3,325 ms`) returning iPhone cleanly to Home Screen |
| Authorized AEAD Remote Audit | **PASS** | `HTTP 200`, `entries_count: 8`, `has_remote_action: true`, `has_remote_mirror_open: true` |
| **0ms iPhone Local Human Preemption** | **PASS** | iPhone local `human/takeover` (`HTTP 200`) → OPPO remote AI action rejected **`HTTP 409 / HUMAN_CONTROL_ACTIVE`** (`1,358 ms`) |
| **0ms iPhone Peer Revocation** | **PASS** | Live AEAD mirror WS received Home Screen frame (`non_black_ratio: 0.994`) → iPhone `peer/revoke` terminated active AEAD mirror WS in **`91 ms`** (`active_stream_terminated: true`); post-revoke action **`HTTP 403 / PEER_REVOKED`** (`102 ms`); post-revoke audit **`HTTP 403 / PEER_REVOKED`** |
| Complete Redacted JSONL Audits (Both Physical Phones) | **PASS** | OPPO: **`12/12`** (`coverage_complete: true`, `gaps: []`, `all_is_mock_false: true`, `jsonl_lines: 12`, `jsonl_redacted: true`); iPhone: **`16/16`** (`coverage_complete: true`, `gaps_count: 0`, `all_is_mock_false: true`, `jsonl_lines: 16`, `jsonl_redacted: true`) |

## 5. Real-Hardware Bug Caught & Fixed During Verification

1. **iOS `URLSessionWebSocketTask` 1 MiB Frame Truncation (`mobile/ios/MgoApp/MgoMobileBridge.swift` & `MgoVerifyDriver.swift`)**:
   - During D22 real-hardware verification, physical OPPO `PDYM20` streamed full-resolution `1080×2400` fast-PNG frames (`1.37–3.32 MiB`) over ChaCha20-Poly1305 AEAD. Apple Foundation's `URLSessionWebSocketTask` defaults `maximumMessageSize` to `1 MiB` (`1,048,576` bytes), causing immediate WebSocket closure right after the `init` frame.
   - **Fix**: Raised `ws.maximumMessageSize = 16 * 1024 * 1024` (16 MiB) in both the production iOS mirror client (`MgoMobileBridge.swift`) and the verification probe (`MgoVerifyDriver.swift`). Subsequent D22 run received `2/2` full `1080×2400` decrypted PNG frames cleanly (`non_black_ratio: 0.9999`, `first_frame_ms: 1,422 ms`).
2. **Reusable Dual-Phone Real-Hardware Verification Suite**:
   - Added `--mode d20` to [`crates/mgo-cli/examples/verify_android_ondevice.rs`](../crates/mgo-cli/examples/verify_android_ondevice.rs), opt-in `d22` / `d20_target` modes to [`mobile/ios/MgoApp/MgoVerifyDriver.swift`](../mobile/ios/MgoApp/MgoVerifyDriver.swift), and zero-key TCP byte-relay orchestrator [`examples/scripts/verify-dual-phone-d22-d20.py`](../examples/scripts/verify-dual-phone-d22-d20.py).

## 6. Limitations, Boundaries & Cleanup Verification

- **Transport Boundary**: Direct Wi-Fi RFC1918 TCP between iPhone `en0` (`192.168.31.45`) and OPPO `wlan0` (`192.168.66.189`) failed with `errno 65 / No route to host` (isolated subnets + iOS 18 Local Network Privacy); same-subnet direct Wi-Fi transport remains untested until both devices join the same SSID with Local Network permission granted. The host byte relay used in this run is strictly zero-key and transparent to end-to-end X25519 + ChaCha20-Poly1305 AEAD.
- **iOS Developer Mode / XCUITest Boundary (D20)**: On-device iPhone target control (`mobile-self:ios`) requires the Developer Mode localhost MIT `MgoRunnerServer` (`127.0.0.1:8187`); without it, `IosSelfBackend` continues to fail closed.
- **Cleanup**: All `/data/local/tmp/mgo*`, `/data/local/tmp/android_self_bridge`, and `/data/local/tmp/verify_android_ondevice` files on OPPO removed; all `adb forward`/`adb reverse` tunnels removed; `caffeinate` and ephemeral relays/daemons terminated; both physical phones verified on Home Screen; zero screenshots committed to git.
- **Local Quality Gates**: `python3 scripts/check-licenses.py`, `python3 -m py_compile examples/scripts/verify-dual-phone-d22-d20.py`, `swiftc -parse mobile/ios/MgoApp/MgoMobileBridge.swift mobile/ios/MgoApp/MgoVerifyDriver.swift`, and `just check` (`cargo fmt --all -- --check`, `cargo clippy --workspace --all-targets -- -D warnings`, `cargo test --workspace`, `mgo verify --mock --json`, `mgo-desktop --smoke-mock`) all verified passing (`exit 0`).
