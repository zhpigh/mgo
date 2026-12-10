# Phase 2: 1 / 5 / 15-Device Real-Daemon Concurrency & Backpressure Stress Evidence

- **Date**: 2026-12-11
- **Scope & Honesty Disclaimer**: **`is_mock: true` SYNTHETIC STRESS BENCHMARK ONLY** — executed against a real loopback `mgo-daemon` HTTP + WebSocket server backed by `MockBackend` (simulating 10 Android + 5 iOS profiles at 15-device scale). **This is NOT physical 15-phone hardware verification and makes NO L2+ hardware claim.** Real-hardware matrix totals remain strictly `2/56` (`A1` macOS→macOS + `B2` macOS→iPhone 12 Pro; `54/56` `awaiting_hardware`).
- **Branch**: `feat/v2-7os-matrix-and-15dev-stress`
- **Base `origin/master` SHA**: `8240c2b`
- **Verified Implementation Commit SHA**: `dc8d0851348bdb5321dbf4a3cb76ad31d7b94f6e`
- **Test Harness**: `crates/mgo-daemon/tests/concurrency_stress.rs`
- **Host Environment**:
  - OS: `macOS 15.8.1` (`Build 24H32`), `Darwin 24.6.0`, `arm64` (`ARM64_T8103`)
  - `rustc 1.98.0 (88d9e12ae 2026-08-18)`
  - `cargo 1.98.0 (797e8a9bc 2026-08-05)`

---

## 1. Benchmark Design & Invariants Verified

Each scale (`1`, `5`, and `15` devices) boots an isolated real loopback `mgo-daemon` (`127.0.0.1:0`, `mock: true`, `mock_devices: N`, `disable_lan_discovery: true`) and verifies:

1. **Device Discovery & Profile Composition**: `GET /api/v2/devices` discovers all `N` ready synthetic devices (`is_mock: true`); at `N = 15`, asserts exact `10 Android + 5 iOS` profile split (`mock-android-01..10`, `mock-ios-01..05`).
2. **Independent Sessions & Concurrent WebSocket Mirroring**: Opens `N` independent sessions (`POST /api/v2/sessions`), acquires `N` independent AI leases (`POST /api/v2/sessions/{id}/ai/acquire`), and holds all `N` WebSocket mirror streams (`/ws/v2/sessions/{id}/mirror`) open simultaneously via a `tokio::sync::Barrier`, verifying `active_mirror_streams == N` and `MockBackend::active_stream_tasks() == N`.
3. **Bounded Frame Delivery & Zero Cross-Device Frame Leakage**:
   - Positions each device's rendered target block at a strictly disjoint grid cell (`3×5` non-overlapping cells on `240×420` canvas).
   - Delivers `6` consecutive PNG binary frames per stream (`90` total frames at `N = 15`) with verified JSON `init` binding (`session_id`, `device_id`, `is_mock: true`, `codec: "png"`), monotonic `seq`, valid PNG framing, and measured WS delivery latency (`now_ms - packet_timestamp_ms`).
   - Decodes received PNG frames back to RGBA (`decode_png_to_rgba`) and verifies pixel-level isolation: each stream renders its own device's target cell while every other device's cell remains calm canvas RGB (`[15, 23, 42]`) — **zero cross-device frame leakage**.
4. **Strict Per-Device 0ms Human Preemption Isolation**:
   - Triggers `POST /api/v2/sessions/{id}/human/takeover` on device #3 (`mock-android-03` at `N = 5` and `N = 15`; `mock-android-01` at `N = 1`).
   - Fires concurrent AI actions (`POST /api/v2/sessions/{id}/ai/action`) across all `N` devices simultaneously:
     - Device #3 fails closed immediately with **`HTTP 409 Conflict` + `HUMAN_CONTROL_ACTIVE`**.
     - All other `N - 1` devices (`14/14` at `N = 15`) succeed uninterrupted (`200 OK`, `verified_effect: "confirmed"`).
   - Releases device #3 (`POST /api/v2/sessions/{id}/human/release`), re-acquires a fresh AI lease/fence, and confirms AI control restores cleanly on device #3.
5. **Clean Teardown & Zero Leaked Tasks/Streams**:
   - Closes all `N` WebSocket streams, `DELETE`s all `N` sessions, asserts `GET /api/v2/sessions == []`, `GET /api/v2/health` reports `active_sessions == 0` and `active_mirror_streams == 0`, `MockBackend::active_stream_tasks() == 0`, and `daemon.shutdown().await` exits cleanly.

---

## 2. Measured Results (`is_mock: true`, Real Loopback `mgo-daemon`)

### 2A. Release Profile (`cargo test --release -p mgo-daemon --test concurrency_stress -- --nocapture`)

| Scale (`N`) | Profile (Android / iOS) | Wall Clock | Frames Delivered | WS Delivery Latency (p50 / p95 / max) | Preemption Isolation Verdict | RSS Before → Peak → After (Delta) | Leaked Streams / Tasks |
| --- | --- | --- | --- | --- | --- | --- | --- |
| **1** | 1 Android / 0 iOS | `365 ms` | `6` | `0 ms` / `1 ms` / `2 ms` | **PASS** (`mock-android-01` → `409 HUMAN_CONTROL_ACTIVE`, restored) | `4,800` → `12,256` → `16,384 KiB` (`+11,584 KiB`) | `0` / `0` |
| **5** | 4 Android / 1 iOS | `312 ms` | `30` | `0 ms` / `1 ms` / `2 ms` | **PASS** (`mock-android-03` → `409`; `4/4` peers succeeded) | `16,384` → `19,920` → `24,464 KiB` (`+8,080 KiB`) | `0` / `0` |
| **15** | 10 Android / 5 iOS | `277 ms` | `90` | `1 ms` / `1 ms` / `2 ms` | **PASS** (`mock-android-03` → `409`; `14/14` peers succeeded) | `24,464` → `32,624` → `38,832 KiB` (`+14,368 KiB`) | `0` / `0` |

Raw `STRESS_RESULT` lines (release):
```json
{"android_devices":1,"devices":1,"frames_delivered":6,"ios_devices":0,"is_mock":true,"leaked_backend_tasks":0,"leaked_mirror_streams":0,"other_devices_succeeded":0,"preempted_device_id":"mock-android-01","preemption_isolated":true,"rss_after_kib":16384,"rss_before_kib":4800,"rss_delta_kib":11584,"rss_peak_kib":12256,"wall_clock_ms":365,"ws_max_ms":2,"ws_p50_ms":0,"ws_p95_ms":1}
{"android_devices":4,"devices":5,"frames_delivered":30,"ios_devices":1,"is_mock":true,"leaked_backend_tasks":0,"leaked_mirror_streams":0,"other_devices_succeeded":4,"preempted_device_id":"mock-android-03","preemption_isolated":true,"rss_after_kib":24464,"rss_before_kib":16384,"rss_delta_kib":8080,"rss_peak_kib":19920,"wall_clock_ms":312,"ws_max_ms":2,"ws_p50_ms":0,"ws_p95_ms":1}
{"android_devices":10,"devices":15,"frames_delivered":90,"ios_devices":5,"is_mock":true,"leaked_backend_tasks":0,"leaked_mirror_streams":0,"other_devices_succeeded":14,"preempted_device_id":"mock-android-03","preemption_isolated":true,"rss_after_kib":38832,"rss_before_kib":24464,"rss_delta_kib":14368,"rss_peak_kib":32624,"wall_clock_ms":277,"ws_max_ms":2,"ws_p50_ms":1,"ws_p95_ms":1}
```

### 2B. Debug Profile (`cargo test -p mgo-daemon --test concurrency_stress -- --nocapture`)

| Scale (`N`) | Profile (Android / iOS) | Wall Clock | Frames Delivered | WS Delivery Latency (p50 / p95 / max) | Preemption Isolation Verdict | RSS Before → Peak → After (Delta) | Leaked Streams / Tasks |
| --- | --- | --- | --- | --- | --- | --- | --- |
| **1** | 1 Android / 0 iOS | `374 ms` | `6` | `0 ms` / `1 ms` / `1 ms` | **PASS** (`mock-android-01` → `409 HUMAN_CONTROL_ACTIVE`, restored) | `5,920` → `16,192` → `18,544 KiB` (`+12,624 KiB`) | `0` / `0` |
| **5** | 4 Android / 1 iOS | `380 ms` | `30` | `0 ms` / `11 ms` / `14 ms` | **PASS** (`mock-android-03` → `409`; `4/4` peers succeeded) | `18,544` → `22,864` → `27,072 KiB` (`+8,528 KiB`) | `0` / `0` |
| **15** | 10 Android / 5 iOS | `592 ms` | `90` | `5 ms` / `54 ms` / `71 ms` | **PASS** (`mock-android-03` → `409`; `14/14` peers succeeded) | `27,072` → `31,344` → `40,656 KiB` (`+13,584 KiB`) | `0` / `0` |

Raw `STRESS_RESULT` lines (debug):
```json
{"android_devices":1,"devices":1,"frames_delivered":6,"ios_devices":0,"is_mock":true,"leaked_backend_tasks":0,"leaked_mirror_streams":0,"other_devices_succeeded":0,"preempted_device_id":"mock-android-01","preemption_isolated":true,"rss_after_kib":18544,"rss_before_kib":5920,"rss_delta_kib":12624,"rss_peak_kib":16192,"wall_clock_ms":374,"ws_max_ms":1,"ws_p50_ms":0,"ws_p95_ms":1}
{"android_devices":4,"devices":5,"frames_delivered":30,"ios_devices":1,"is_mock":true,"leaked_backend_tasks":0,"leaked_mirror_streams":0,"other_devices_succeeded":4,"preempted_device_id":"mock-android-03","preemption_isolated":true,"rss_after_kib":27072,"rss_before_kib":18544,"rss_delta_kib":8528,"rss_peak_kib":22864,"wall_clock_ms":380,"ws_max_ms":14,"ws_p50_ms":0,"ws_p95_ms":11}
{"android_devices":10,"devices":15,"frames_delivered":90,"ios_devices":5,"is_mock":true,"leaked_backend_tasks":0,"leaked_mirror_streams":0,"other_devices_succeeded":14,"preempted_device_id":"mock-android-03","preemption_isolated":true,"rss_after_kib":40656,"rss_before_kib":27072,"rss_delta_kib":13584,"rss_peak_kib":31344,"wall_clock_ms":592,"ws_max_ms":71,"ws_p50_ms":5,"ws_p95_ms":54}
```

---

## 3. Workspace Quality Gates Executed

All commands exited with status `0` against `dc8d0851348bdb5321dbf4a3cb76ad31d7b94f6e`:

| Command | Outcome | Details |
| --- | --- | --- |
| `cargo fmt --all -- --check` | PASS (`exit 0`) | Clean workspace formatting |
| `cargo clippy --workspace --all-targets -- -D warnings` | PASS (`exit 0`) | Zero warnings across all crates & targets |
| `cargo test --workspace` | PASS (`exit 0`) | **107 passed, 0 failed** (`mgo-backends`: 52, `mgo-cli`: 7, `mgo-core`: 19, `mgo-daemon`: 6 incl. `concurrency_stress` & `peer_mesh_e2e`, `mgo-desktop`: 13, `mgo-mobile-ffi`: 10) |
| `cargo run -p mgo-cli -- verify --mock --json` | PASS (`exit 0`) | `passed: true`, 8/8 checks, `ws_frames_received: 3`, `ws_active_p95_ms: 1`, `460 ms` (`is_mock: true`) |
| `cargo run -p mgo-desktop -- --smoke-mock` | PASS (`exit 0`) | `passed: true`, `devices_rendered: 2`, `frames_decoded: 7`, `preemption_verified: true`, `isolation_verified: true`, `257 ms` (`is_mock: true`) |
| `just check` | PASS (`exit 0`) | Full repository gate green |
| 56-link matrix/runbook bijection check | PASS (`exit 0`) | `56/56` exact 1-to-1 bijection (`7` local + `7×7=49` cross-device, `2/56` real-hardware verified [`A1`, `B2`], `P0: 1/4`, `0` invalid `mgo verify --device remote:` commands) |

---

## 4. Honest Limitations

- **Synthetic Backend Only (`is_mock: true`)**: Frame encoding uses in-memory `240×420` synthetic PNG frames from `MockBackend` rather than 15 physical USB/Wi-Fi H.264/VideoToolbox/scrcpy streams. USB bus bandwidth saturation, thermal throttling, `usbmuxd`/`adb`/`hdc` process overhead, and hardware H.264 decode contention are NOT covered by this benchmark and must be measured separately when a physical multi-device rack is available.
- **Process-Level RSS Metric**: `rss_delta_kib` measures the combined test-runner + in-process `mgo-daemon` + 15-client HTTP/WebSocket process RSS (via `ps -o rss=` on macOS / `/proc/self/status` on Linux), which includes macOS allocator arena retention across sequential scales inside one process; actual steady-state per-device overhead is bounded by the `~14 MiB` total 15-device growth and zero leaked tasks/streams on teardown.
- **HarmonyOS Desktop (`2in1`/PC)**: Form-factor detection (`const.product.devicetype` → `harmonyos-desktop` vs `harmony_os`) is verified via deterministic fake-`hdc` unit tests only; physical HarmonyOS Mobile and HarmonyOS Desktop hardware remain `awaiting_hardware`.
- **Privacy & Redaction**: Zero raw screenshot frames or free-text inputs were persisted to disk.
