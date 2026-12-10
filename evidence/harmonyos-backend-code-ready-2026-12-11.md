# HarmonyOS Backend Code-Ready Verification Evidence (Item 348)

- **Date**: 2026-12-11
- **Status**: **`code_ready` / `awaiting_hardware`** (deterministic synthetic & fake-`hdc` verification ONLY; physical HarmonyOS hardware remains **unverified** — no L2+ hardware claim)
- **Branch**: `feat/v2-harmonyos-full-backend`
- **Base `master` SHA**: `a5e4838ac7672d5765724c91badd63c1a9468139`
- **Verified Implementation Commit SHA**: `065abccb28ce67f32c8875449399645a620e651b`
- **File Scope (Strict Isolation)**:
  - `crates/mgo-backends/src/harmonyos.rs`
  - `evidence/harmonyos-backend-code-ready-2026-12-11.md`
- **Host Environment**:
  - OS: `macOS 15.8.1` (`Build 24H32`), `arm64`
  - `rustc 1.98.0 (88d9e12ae 2026-08-18)`
  - `cargo 1.98.0 (797e8a9bc 2026-08-05)`
  - Physical HarmonyOS device / host `hdc`: **not attached (`awaiting_hardware`)**

---

## 1. Implemented Capabilities (`crates/mgo-backends/src/harmonyos.rs`)

All code is Apache-2.0/MIT clean-room Rust with zero additional dependencies and strict fail-closed semantics:

1. **Auto-Discovery & Target State Parsing (`hdc list targets -v` / `hdc list targets`)**:
   - `discover_hdc_binary()` searches in strict precedence: `HDC_BIN` → `PATH` → SDK env vars (`DEVECO_SDK_HOME`, `OHOS_SDK_HOME`, `HOS_SDK_HOME`, `HARMONYOS_SDK_HOME`, `HM_SDK_HOME`) → standard DevEco Studio / OpenHarmony SDK locations on macOS, Linux, and Windows (newest versioned SDK directory first).
   - `parse_hdc_targets_verbose()` / `parse_hdc_targets()` parses both `-v` tabular output and plain target lines, rejects `[Empty]`, `[Fail]`/`[Error]` banners, and malformed/injected target tokens via `validate_hdc_target()`.
   - `Offline`, `Unauthorized`, and `Unavailable` targets fail closed with all capture/control capabilities set to `false` and return `BackendError::Unavailable` / `BackendError::Unauthorized` / `BackendError::DeviceNotFound`.
   - `discover()` honestly reports `awaiting_hardware: physical HarmonyOS device unverified` in `detail` and reports genuine observed dimensions `(0, 0)` until observed from a real captured PNG.

2. **Real Screen Capture & Bounded Live PNG Streaming (`snapshot_display` + `hdc file recv`)**:
   - Captures via unique per-capture remote path `/data/local/tmp/mgo_snap_<uuid>.png` with bounded timeouts (`8s` capture/pull, `3s` remote cleanup) and local `TempFileGuard` cleanup.
   - Always deletes remote temp files via `hdc -t <target> shell rm -f /data/local/tmp/mgo_snap_<uuid>.png` on both success and failure paths (verified even when `hdc file recv` fails).
   - Decodes genuine PNG natively via `mgo_core::decode_png_to_rgba` (with optional `ffmpeg` JPEG-to-PNG fallback if a device emits JPEG magic bytes) and records genuine capture timestamps immediately upon `snapshot_display` completion.
   - **Honest timestamps**: `latest_rgba` reuses recent active stream frames (`<= 400ms`) strictly preserving their original `captured_at_ms` (NEVER forging `now_ms()` on stale/cached frames); `fresh_rgba_after` always captures a fresh frame at/after `min_timestamp_ms`.
   - `start_stream` runs a bounded `VideoCodecKind::Png` broadcast stream with genuine frame dimensions, `Weak` registry back-reference (zero refcount cycles), automatic idle shutdown when all `StreamHandle` receivers drop, automatic fail-closed shutdown after consecutive capture errors, and explicit `stop_stream` / `Drop` cleanup.

3. **Real UI Layout Tree (`uitest dumpLayout`)**:
   - Executes `hdc -t <target> shell uitest dumpLayout -p /data/local/tmp/mgo_layout_<uuid>.json`, pulls via `hdc file recv`, unconditionally removes the remote temp JSON via `shell rm -f`, and parses nested HarmonyOS JSON into `HarmonyLayoutNode` / `mgo_core::UiNode` with bounded depth (`128`) and node count (`4096`).
   - Parses `[left,top][right,bottom]` bounds, `text`/`description`, `type`/`role`, `id`/`key`/`accessibilityId`, string or boolean `clickable`/`enabled`/`visible` flags, and fails closed (`clickable = false`) on disabled widgets (`enabled == false`) and malformed JSON.

4. **Real Device-Level Input & Generic App Launch (`uitest uiInput` + `aa start`)**:
   - `Action::Tap`, `Action::Swipe` (bounded pixel/sec velocity `200..=40000`), `Action::Home`, `Action::Back`, `Action::Key`, `Action::Text`, and `HumanInputEvent` (`PointerDown`/`PointerMove`/`PointerUp` distinguishing tap `click` vs drag `drag`, plus `KeyPress`) all execute through `hdc -t <target> shell uitest uiInput ...`.
   - Strict shell-injection prevention:
     - `validate_hdc_target`: rejects empty, leading `-`, whitespace, and shell metacharacters.
     - `validate_harmony_coord`: validates `0..=32767` (rejects negative/flag-like values).
     - `validate_harmony_key`: strict allowlist of symbolic keys (`Home`, `Back`, `Power`) and OpenHarmony numeric keycodes (`Enter`/`2054`, `VolumeUp`/`16`, `VolumeDown`/`17`, `Tab`/`2049`, `Space`/`2050`, `Backspace`/`2055`, `Escape`/`2070`, D-pad arrows, `KEY_<1..=9999>`, `<1..=9999>`), rejecting all unknown tokens and shell metacharacters.
     - `posix_single_quote`: single-quotes text with `'\''` escaping while rejecting NUL and all ASCII control characters (`0x00..=0x1f`, `0x7f`) and oversized payloads (`> 1024B`). Raw free-text is never echoed in `ActionExecResult.detail` or logs.
   - Generic `Action::LaunchApp { app_id }`: `parse_harmony_launch_target()` accepts `<bundle>` (defaulting ability to `EntryAbility`) or `<bundle>/<ability>`, enforcing `mgo_core::validate_app_id()` on both components with zero hardcoded app names, executing `hdc -t <target> shell aa start -b <bundle> -a <ability>`.

---

## 2. Deterministic Verification Commands & Outcomes

All commands exited with status `0` against implementation commit `065abccb28ce67f32c8875449399645a620e651b`:

| Command | Outcome | Details |
| --- | --- | --- |
| `cargo fmt --all -- --check` | PASS (`exit 0`) | Clean formatting across workspace |
| `cargo clippy --workspace --all-targets -- -D warnings` | PASS (`exit 0`) | Zero compiler/clippy warnings |
| `cargo test -p mgo-backends harmonyos` | PASS (`exit 0`) | **14 passed, 0 failed** (`1.92s`) |
| `cargo test --workspace` | PASS (`exit 0`) | **61 passed, 0 failed** (`mgo-backends`: 30, `mgo-cli`: 6, `mgo-core`: 16, `mgo-daemon`: 2, `mgo-desktop`: 7) |
| `cargo run -p mgo-cli -- verify --mock --json` | PASS (`exit 0`) | 8/8 checks passed (`is_mock: true`, `747ms`) |
| `cargo run -p mgo-desktop -- --smoke-mock` | PASS (`exit 0`) | `passed: true`, `is_mock: true`, `devices_rendered: 2`, `frames_decoded: 6`, `preemption_verified: true` (`226ms`) |
| `just check` | PASS (`exit 0`) | Full repo quality gate green |

### HarmonyOS Deterministic Test Suite (14 Tests)

Unit tests (cross-platform: macOS / Linux / Windows):
1. `harmonyos::tests::parses_hdc_targets_standard_and_verbose_states`
2. `harmonyos::tests::discovers_hdc_in_precedence_order`
3. `harmonyos::tests::harmony_target_and_coord_validation_blocks_injection`
4. `harmonyos::tests::harmony_key_allowlist_blocks_shell_injection_and_unknown_tokens`
5. `harmonyos::tests::posix_single_quote_neutralizes_metacharacters_and_rejects_controls`
6. `harmonyos::tests::parses_generic_harmony_launch_target_strictly`
7. `harmonyos::tests::builds_safe_harmony_action_args`
8. `harmonyos::tests::parses_harmony_bounds_and_dump_layout_json`
9. `harmonyos::tests::missing_hdc_fails_closed_cleanly`

Fake-`hdc` end-to-end integration tests (`#[cfg(unix)]`, isolated per-test temp directories, zero shared state, zero env-var mutation):
10. `harmonyos::tests::fake_hdc_tests::fake_hdc_discovery_handles_empty_ready_offline_and_unauthorized`
11. `harmonyos::tests::fake_hdc_tests::fake_hdc_capture_stream_honest_timestamps_and_temp_cleanup`
12. `harmonyos::tests::fake_hdc_tests::fake_hdc_never_forges_timestamp_on_cached_stream_frame`
13. `harmonyos::tests::fake_hdc_tests::fake_hdc_ui_tree_pulls_parses_and_cleans_remote_json`
14. `harmonyos::tests::fake_hdc_tests::fake_hdc_actions_human_input_and_injection_rejection`

---

## 3. Honest Limitations & `awaiting_hardware` Boundary

- **Physical HarmonyOS hardware is NOT verified (`awaiting_hardware`)**: No HarmonyOS phone/tablet or DevEco `hdc` daemon was attached to this build host. All live-transport paths (`list targets -v`, `snapshot_display`, `file recv`, `rm -f`, `uitest dumpLayout`, `uitest uiInput`, `aa start`) were verified strictly against a deterministic fake-`hdc` script fixture.
- **No L2+ claim**: HarmonyOS links remain **unverified** in the hardware matrix until named-device evidence is collected on a real HarmonyOS device.
- **Stream transport**: Live streaming uses bounded `snapshot_display` + `hdc file recv` PNG frames (`VideoCodecKind::Png`) rather than a hardware H.264 encoder pipeline; real-device FPS and latency will be measured once physical hardware is attached.
- **Privacy & Redaction**: Zero screenshot frames or free-text inputs are persisted to disk; temporary capture/layout files are deleted immediately via `TempFileGuard` and remote `rm -f`.
