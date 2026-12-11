# Real-Device Verification Evidence — B1 (`macOS → Android`)

- **Date**: 2026-12-11
- **Branch**: `feat/v2-real-b1-android-verify`
- **Base Commit SHA**: `640e172a63e5f2584260d7fc0719e257ac325556`
- **Link Verified**: `B1` (Direction B: `macOS → Android`, **P0 2/4** alongside `B2`)
- **Mock Mode**: **NO** (`is_mock: false` across health, discovery, session, live WS H.264 mirror, observe, MCP/CLI actions, metrics, desktop GUI, and audit)
- **Privacy & Safety**: Zero screenshots or free-text payloads committed to git or left on disk (all temporary `/tmp/mgo-b1-*.png` window captures were deleted immediately after visual inspection); zero personal/messaging/payment/social apps touched; only safe reversible operations (`com.android.settings`, scroll inside Settings, `Back`, `Home`, and Home Screen Page 1 ↔ Page 2 swipe & return) were executed, leaving the phone cleanly on Home Screen Page 1.

## Hardware & Toolchain Environment

| Component | Exact Observed Value |
|---|---|
| Host OS | macOS `15.8.1` (Build `24H32`, `arm64`, Apple M1, `1440×900`, `AXIsProcessTrusted = true`) |
| Rust Toolchain | `rustc 1.98.0 (88d9e12ae 2026-08-18)`, `cargo 1.98.0 (797e8a9bc 2026-08-05)` |
| ADB | `Android Debug Bridge version 1.0.41 (37.0.1-15733141)` at `/Users/zhanping/Library/Android/sdk/platform-tools/adb` |
| scrcpy-server | Apache-2.0 `scrcpy 5.0.1` (`/opt/homebrew/share/scrcpy/scrcpy-server`, `733,930` bytes) |
| ffmpeg | `/opt/homebrew/bin/ffmpeg` (used in-memory for GOP latest-frame RGBA decode) |
| Target Device | **OPPO `PDYM20`** (`OP4E21`), ADB serial **`DEEILVH6XOHQH6FM`** |
| Target OS | Android `12` (API `31`, build `PDYM20_11_F.44`), physical `1080×2400` @ `480 dpi` |
| Connection | Wired USB (`usb:17825792X`, unlocked & ADB-authorized) |
| Hardware Video Encoder | `c2.mtk.avc.encoder` (16px alignment → `1072×2400` full-height H.264 Annex-B via `SurfaceControl`) |

## Real-Hardware Bugs Found & Fixed During B1 Verification

Testing against the physical OPPO `PDYM20` (Android 12, ColorOS / MediaTek) uncovered four real Android/`scrcpy 5.0.1` edge bugs that mock tests did not expose. All four were fixed in this branch with deterministic unit test coverage:

1. **Slow ART cold-boot startup timeout (`crates/mgo-backends/src/android.rs`)**:
   - On OPPO Android 12 (`shell` uid 2000), `app_process` falls back from `/system/framework/arm64/boot.art` and takes **~6.9s** before `scrcpy-server 5.0.1` binds `localabstract:scrcpy_<scid>`. The previous hardcoded `40 × 75ms = 3.0s` loop timed out 100% of the time (`timed out waiting for scrcpy-server video socket`).
   - **Fix**: Replaced the hardcoded 3s loop with a configurable `startup_timeout` defaulting to `15s` (`100ms` poll interval), plus dead-stream pruning when `reader_task.is_finished()`.
2. **Initial IDR keyframe race & static-screen black frame (`crates/mgo-backends/src/android.rs`, `android_protocol.rs`)**:
   - `ensure_stream` previously stopped after reading `SPS/PPS` (`is_config`) and `start_stream` returned `initial_keyframe: None`, allowing `reader_task` to broadcast the initial IDR keyframe before the WS client subscribed (and leaving late-joining clients like `mgo-desktop` black on static screens).
   - **Fix**: Synchronously capture both `SPS/PPS` and the first IDR keyframe before spawning `reader_task`, populate `StreamHandle::initial_keyframe` from `gop_frames`, request native full resolution (`max_size=0` → `1072×2400`), set `video_codec_options=i-frame-interval:int=2,repeat-previous-frame-after:long=500000` (verified honored by `c2.mtk.avc.encoder`), and raise `MAX_GOP_PACKETS` to `120`.
3. **`ffmpeg` stdin/stdout Unix pipe deadlock (`crates/mgo-backends/src/android.rs`)**:
   - `decode_gop_latest_rgba` previously wrote the entire H.264 GOP to `ffmpeg` `stdin` before reading `stdout`. Once a multi-frame `1072×2400` GOP exceeded the 64 KiB OS pipe buffer, `ffmpeg` blocked writing 10.29 MB raw RGBA frames while Rust blocked writing `stdin`.
   - **Fix**: Concurrently drive `stdin` write and streaming `stdout` read via `tokio::join!` into a bounded double-buffered `frame_bytes` buffer with `kill_on_drop(true)` inside a 4s timeout.
4. **Post-action settle timing & mirror error logging (`crates/mgo-backends/src/android.rs`, `crates/mgo-daemon/src/lib.rs`)**:
   - `fresh_rgba_after` previously compared against `started_ms` without waiting for a post-action settle frame after `execute_action` returned, capturing pre-transition frames or falling back to a 3.4s mismatched-resolution `adb screencap`.
   - **Fix**: Wait boundedly on `stream.tx` for a genuine frame emitted `>= now_ms().max(min_ts) + 400ms` (1500ms budget) so before/after comparisons always share the live scrcpy stream resolution; also log `warn!` in `handle_mirror_socket` when `start_stream` fails.

## Verification Results (`is_mock: false`)

### 1. Discovery (`mgo doctor --json` & `mgo devices --json`)
- Ephemeral loopback daemon started cleanly on `http://127.0.0.1:17345` (`mock=false`).
- `mgo --daemon-url http://127.0.0.1:17345 doctor --json`:
  - `host.desktop`: `ok` (`macOS 1440×900`, `accessibility_trusted: true`)
  - `android.adb`: `ok` (`adb 1.0.41 (37.0.1-15733141) — 1/1 devices ready`)
  - `android.scrcpy_server`: `ok` (`scrcpy-server 5.0.1`)
  - `runtime.daemon`: `ok` (`daemon_reachable: true`, HTTP `200`)
  - `runtime.mgo_desktop`: `ok`
- `mgo --daemon-url http://127.0.0.1:17345 devices --json`:
  - `id: "android:DEEILVH6XOHQH6FM"`, `name: "PDYM20"`, `platform: "android"`, `target_kind: "attached_phone"`, `state: "ready"`, `is_mock: false`, `width: 1080`, `height: 2400`.
  - All capabilities `true`: `video_stream`, `screenshot_rgba`, `ui_tree`, `touch`, `pointer`, `keyboard`, `text_input`, `launch_app`, `clipboard_readback`, `human_preemption`.

### 2. Real `scrcpy 5.0.1` Live H.264 Video Mirroring & Telemetry
- **WebSocket `init` (`WS /ws/v2/sessions/{id}/mirror`)**: `codec: "h264"`, `width: 1072`, `height: 2400`, `is_mock: false`, `device_id: "android:DEEILVH6XOHQH6FM"`.
- **In-memory H.264 Decode Check**: Decoded live `1072×2400` RGBA frame in memory via `ffmpeg` (`mean_lum = 147.8`, `non_black_ratio = 1.000`, genuine bright Android 12 Home Screen).
- **Stream Delivery Metrics (`GET /api/v2/metrics`, `mgo_metrics`, `mgo stats --json`)**:
  - Total WS binary packets received during test run: **`183`** (`1` SPS/PPS config, `2` IDR keyframes, `180` delta frames), **`frames_dropped: 0`**.
  - Active-motion rate during Settings scroll: **`48` frames in `2.16s` (`22.3 FPS`)**.
  - Measured WS delivery latency: **`ws_latency_p50_ms: 0`**, **`ws_latency_p95_ms: 1`**.
  - Non-config packet timestamps strictly monotonic (`True`).

### 3. 14-Tool `mgo mcp` + CLI `--json` + Native Control + 4-Layer Effect Verification
- **14-Tool MCP Discovery (`mgo --daemon-url http://127.0.0.1:17345 mcp`)**: `tools/list` returned all **14** tools (`mgo_devices`, `mgo_open_session`, `mgo_session_status`, `mgo_observe`, `mgo_ai_acquire`, `mgo_action`, `mgo_launch_app`, `mgo_human_takeover`, `mgo_human_release`, `mgo_peer_list`, `mgo_peer_pair`, `mgo_audit`, `mgo_metrics`, `mgo_doctor`).
- **`mgo_observe`**: `1072×2400`, `34` live Android `uiautomator` nodes, `4,344,024`-byte PNG base64 in memory, `is_mock: false`.
- **High-Risk Policy Gate + Daemon-Signed Single-Use Approval**:
  - Unapproved `mgo_launch_app("com.android.settings")` failed closed with **`HTTP 403 Forbidden` / `APPROVAL_REQUIRED`**.
  - Issued single-use daemon-signed `ApprovalToken` via `mgo --daemon-url http://127.0.0.1:17345 --json approve --session <sid> --app-id com.android.settings launch-app com.android.settings`.
- **Approved `LaunchApp("com.android.settings")` + Idempotency Replay**:
  - First call (`operation_id: ae1bc67d-eb25-4942-910c-9c1d055e9e9c`): `deduplicated: false`, `status: "sent"`, **`verified_effect: "confirmed"`**, `before_age_ms: 678`, `changed_pixels: 2,453,203`, `cluster_pixels: 2,444,007`, `cluster_bbox: [0, 24, 1071, 2379]`.
  - Replay with identical `operation_id`: **`deduplicated: true`**, returned cached `confirmed` verdict without re-executing.
- **Native `scrcpy 5.0.1` Control & Visible Effect Verification**:
  - Safe swipe inside Settings (`(536,1650) → (536,750)`, `350ms`): `status: "sent"`, **`verified_effect: "confirmed"`**, `changed_pixels: 239,527`, `cluster_pixels: 14,264`, `cluster_bbox: [71, 1894, 179, 2057]`.
  - Native `scrcpy` `Key("Back")`: `status: "sent"`, **`verified_effect: "confirmed"`**, `changed_pixels: 2,459,485`, `cluster_pixels: 2,456,597`, `cluster_bbox: [0, 24, 1071, 2379]` (returned cleanly to Home Screen).
  - CLI `--json` `mgo action --session <sid> home`: `status: "sent"`, `verified_effect: "ambiguous"` (`changed_pixels: 9`, `cluster_pixels: 3 < 24` — phone was already on Home Screen, proving zero false positives).

### 4. 0ms Cross-Session Human Preemption, Complete Audit & Graceful Shutdown
- **0ms Cross-Session Preemption**:
  - Acquired AI lease (`fence_epoch = 4`), then invoked separate CLI `mgo takeover --session <sid> --reason real_b1_human_override` → owner transitioned immediately to `human` (`fence_epoch = 5`).
  - Concurrent REST AI action with stale lease/fence rejected in **`1.32 ms`** with **`HTTP 409 Conflict` / `HUMAN_CONTROL_ACTIVE`**.
  - Concurrent MCP `mgo_action` rejected with **`HTTP 409 Conflict` / `HUMAN_CONTROL_ACTIVE`**.
  - CLI `mgo release --session <sid>` transitioned to `idle` (`fence_epoch = 6`), and subsequent `mgo_ai_acquire` cleanly restored AI control (`fence_epoch = 7`).
- **Complete Redacted Audit**:
  - `mgo_audit` returned **`18/18`** session entries (`26` total daemon JSONL lines, `8,529` bytes), **`coverage_complete: true`**, `gaps: []`, `is_mock: false` on every entry.
  - Verified zero leaks of `ApprovalToken` `signature` or `nonce` in `/tmp/mgo-b1-audit.jsonl` (temp audit file deleted after inspection).
- **Graceful `SIGTERM` Shutdown**:
  - `kill -TERM` on `mgo daemon` drained cleanly in **`23 ms`** (`mgo daemon shutdown complete streams_stopped=1 sessions_closed=1`, exit code `0`).
  - Post-shutdown verification confirmed **0** host `mgo-daemon`/`mgo-desktop`/`scrcpy-server` processes, **0** `adb forward --list` entries, and **0** `scrcpy` processes running on OPPO `PDYM20`.

### 5. Real GUI `mgo-desktop` Visual & Interactive Self-Test
- Launched `./target/debug/mgo-desktop --daemon-url http://127.0.0.1:17345 --verbose` on macOS Apple M1 (`Metal`, `PostMultiplied` alpha, `scale_factor=2.0`, window `330×720` logical).
- Hardware Apple VideoToolbox H.264 decode (`backend=videotoolbox`): **`190`** frames decoded, **`0`** dropped, peak active **`25.26 FPS`**, `decode_p50_us = 26,245` (`26.2 ms`), `decode_p95_us = 28,584` (`28.6 ms`); daemon WS reported `frames_sent = 166`, `frames_dropped = 0`, `ws_latency_p50_ms = 0`, `ws_latency_p95_ms = 0..1`.
- Captured and visually inspected three temporary window screenshots (`screencapture -x -l <wid>`) before immediately deleting all three:
  1. **Idle**: Frameless transparent rounded phone bezel with natural macOS drop shadow, zero outer rectangular border, zero dark corner artifacts, zero Hall-of-Mirrors, crisp bright live OPPO Android 12 Home Screen (Page 1).
  2. **After real pointer drag left directly on `mgo-desktop` window**: Visibly swiped OPPO Android 12 Home Screen from Page 1 → Page 2 and lit the green human-control bezel rim + top indicator dot (`owner_kind: "human"`, `fence_epoch: 2`).
  3. **After real pointer drag right directly on `mgo-desktop` window**: Visibly swiped OPPO Android 12 cleanly back to Home Screen Page 1.
- Deleted all temporary `/tmp/mgo-*.png` captures immediately after visual inspection (`0` screenshots committed to git).

## Quality Gates

- `python3 scripts/check-licenses.py` — PASS
- `cargo fmt --all -- --check` — PASS
- `cargo clippy --workspace --all-targets -- -D warnings` — PASS
- `cargo test --workspace` — PASS (including new unit tests for `build_scrcpy_501_server_args_with_keyframe_and_repeat_options`, `start_stream_delivers_initial_config_and_keyframe_to_cold_and_late_subscribers`, and `slow_scrcpy_startup_respects_startup_timeout_and_cleans_up_on_timeout`)

## Limitations & Boundaries

- Only **`B1 (macOS → Android)`** on OPPO `PDYM20` (`DEEILVH6XOHQH6FM`, Android 12) was hardware-verified in this run.
- `c2.mtk.avc.encoder` enforces 16px width alignment (`1080×2400` physical display encodes as `1072×2400` H.264 stream); `scrcpy-server` maps touch coordinates proportionally from video dimensions to physical display coordinates.
- Windows (`B4`, `A2`), Linux (`B5`, `A3`), HarmonyOS (`B3`, `B7`, `B9`, `A4`, `C3`), Android self-control (`C1`), and cross-device peer mesh links (`D*`) remain unverified by this run (`52/56` links remain `awaiting_hardware`).
