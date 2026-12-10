# Evidence: Pure-Native Rust + GPU Hardware-Decoded Minimalist Desktop Mirror (`crates/mgo-desktop`)

- **Date**: 2026-12-11
- **Branch**: `feat/v2-native-gpu-desktop` (branched from `master` at `ccc91ff847995b5d115d06ef35df632033405088`)
- **Host Environment**:
  - OS: `macOS 15.8.1` (`Build 24H32`), `arm64`
  - Toolchain: `rustc 1.98.0 (88d9e12ae 2026-08-18)`, `cargo 1.98.0 (797e8a9bc 2026-08-05)`

## 1. Architecture & License Audit

- **Pure-native Rust GPU stack**: `winit 0.30.13` (Apache-2.0) + `wgpu 25.0.2` (MIT OR Apache-2.0, Metal / DX12 / Vulkan / GLES + automatic software fallback) + `bytemuck 1` (Zlib/Apache-2.0/MIT) + `pollster 0.4` (Apache-2.0/MIT).
- **Hardware-first H.264 & PNG decode**:
  - macOS: direct CoreFoundation / CoreVideo / CoreMedia / VideoToolbox FFI (`VTDecompressionSession`, zero extra crates) with automatic fallback to `openh264`.
  - Cross-platform fallback (Linux / Windows / CI): `openh264 0.9.10` (BSD-2-Clause, compiled from source cleanly with zero external runtime binary).
- **Transitive license audit (`cargo metadata --format-version 1`)**:
  - `388` total workspace + transitive packages.
  - **0 GPL / AGPL / MPL / LGPL-only crates** (`r-efi` is triple-licensed `MIT OR Apache-2.0 OR LGPL-2.1-or-later`, used under MIT/Apache-2.0).

## 2. Binary Size & Compile Time Measurements (`macOS arm64`)

| Metric | Measurement |
| --- | --- |
| Cold release build (`cargo build --release -p mgo-desktop`) | `1m 09s` (`69.45s` wall) |
| Warm incremental release build (`touch main.rs && cargo build --release -p mgo-desktop`) | `4.14s` (`4.195s` wall) |
| Warm incremental debug build (`cargo run -p mgo-desktop -- --smoke-mock`) | `1.17s` |
| Unstripped release binary (`ls -lh target/release/mgo-desktop`) | `13M` (`14,045,856` bytes / `13.40 MiB`) |
| Stripped release binary (`strip target/release/mgo-desktop`) | `10M` (`10,503,496` bytes / `10.02 MiB`) |

## 3. Quality Gate & Smoke Test Outcomes

All commands exited `0`:

1. `cargo fmt --all -- --check` — PASS
2. `cargo clippy --workspace --all-targets -- -D warnings` — PASS (0 warnings)
3. `cargo test --workspace` — PASS (`44 passed; 0 failed`: 13 `mgo-backends`, 6 `mgo-cli`, 16 `mgo-core`, 2 `mgo-daemon`, 7 `mgo-desktop`)
   - `mgo-desktop` unit & integration tests verified:
     - `layout::tests::hidpi_coordinate_mapping_exact_across_1x_2x_and_1_5x`
     - `layout::tests::multi_tile_layout_and_hit_testing_across_1_5_and_15_tiles`
     - `decoder::tests::annex_b_sps_pps_caching_and_prepending`
     - `decoder::tests::real_h264_annex_b_decode_produces_rgba_under_20ms` (verified BOTH Apple VideoToolbox hardware H.264 on macOS arm64 AND cross-platform OpenH264 software H.264 `< 20ms` steady-state)
     - `decoder::tests::png_ws_binary_frame_decodes_to_rgba`
     - `smoke::tests::headless_smoke_multi_device_decode_and_zero_ms_preemption`
     - `smoke::tests::headless_smoke_five_concurrent_devices_without_drops`
4. `just check` (`fmt`, `clippy`, `test`, `verify-mock`, `desktop-smoke`) — PASS
5. `./target/debug/mgo ui --smoke-mock` — PASS (`2 devices`, `8 frames`, `preemption_verified: true`, `isolation_verified: true`, `sessions_cleaned_up: 2`, `180ms`)
6. `./target/release/mgo-desktop --smoke-mock --mock-devices 15`:
   ```json
   {
     "passed": true,
     "is_mock": true,
     "devices_rendered": 15,
     "frames_decoded": 32,
     "decode_latency_p50_ms": 0,
     "decode_latency_p95_ms": 0,
     "decode_latency_max_ms": 1,
     "preemption_verified": true,
     "isolation_verified": true,
     "sessions_cleaned_up": 15,
     "duration_ms": 77
   }
   ```

## 4. Honest Limitations & Scope Boundaries

- End-to-end WS mirror, 15-device concurrency, and 0ms human preemption smoke runs use synthetic `--mock` devices (`is_mock: true`); real H.264 decode tests use synthetic OpenH264-encoded Annex-B keyframes.
- Interactive macOS Metal / Linux Vulkan / Windows DX12 live window rendering was verified at compile time and shader/pipeline API level; automated CI runs headless (`--smoke-mock`, no display server required).
- No physical phone (Android / iPhone / HarmonyOS) stream was tested in this PR; iPhone/Harmony remain unverified per repository guidance.
