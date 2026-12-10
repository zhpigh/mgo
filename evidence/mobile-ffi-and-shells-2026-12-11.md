# Evidence: Shared Rust Mobile Core (`crates/mgo-mobile-ffi`) + Ultra-Thin Native Mobile App Shells (iOS / Android / HarmonyOS)

- **Date**: 2026-12-11
- **Branch**: `feat/v2-mobile-ffi-and-apps`
- **Base Commit SHA**: `a02fe70` (`origin/master`)
- **Host Environment**:
  - OS: `macOS 15.8.1` (`Build 24H32`, `arm64`)
  - Toolchains: `rustc 1.98.0 (88d9e12ae 2026-08-18)`, `cargo 1.98.0 (797e8a9bc 2026-08-05)`, `Apple Swift 6.2.4` (`swiftc`), `clang`, `just`
  - Installed mobile Rust targets: `aarch64-apple-ios`, `aarch64-linux-android`
- **Scope Isolation**: Adds `crates/mgo-mobile-ffi`, updates root `Cargo.toml` workspace members, adds thin native shells under `mobile/ios/MgoApp/`, `mobile/android/`, and `mobile/harmonyos/entry/`, plus this evidence report. Zero overlap with PR #36 (`crates/mgo-backends/src/{windows,linux,android,ios}.rs`, `.github/workflows/ci.yml`, `docs/phase1-matrix.md` untouched).

## 1. Architecture & License Audit

- **Shared Rust Core (`crates/mgo-mobile-ffi`, `crate-type = ["rlib", "staticlib", "cdylib"]`)**:
  - Embeds `mgo-core`, `mgo-daemon`, and `mgo-backends` (`MobileSelfBackend` + `RemotePeerBackend` ChaCha20-Poly1305 AEAD peer mesh + Ed25519 LAN UDP discovery) with zero protocol duplication.
  - Panic-safe C-ABI (`crates/mgo-mobile-ffi/include/mgo_mobile.h`): every `#[unsafe(no_mangle)] pub unsafe extern "C"` entrypoint wraps execution in `std::panic::catch_unwind`, validates non-null pointers and UTF-8, pairs every heap-allocated string with `mgo_mobile_string_free`, and shuts down the embedded daemon + Tokio runtime cleanly in `mgo_mobile_stop`.
  - Zero-dependency Android JNI bridge (`crates/mgo-mobile-ffi/src/jni_bridge.rs`, `#[cfg(target_os = "android")]`) matching `dev.mgo.app.MgoNativeBridge`.
- **License Audit (`cargo metadata --format-version 1`)**:
  - `397` workspace + transitive packages; **0 GPL/AGPL-only crates**.

## 2. Binary Size & Exported Symbol Measurements

| Target / Artifact | Unstripped Size | Stripped Size (`strip -x`) | Notes |
|---|---|---|---|
| Host `aarch64-apple-darwin` `libmgo_mobile_ffi.dylib` | `8,006,640` bytes (`7.64 MiB`) | `5,943,896` bytes (`5.67 MiB`) | Default `--release` profile (no `opt-level = "z"` / LTO applied yet) |
| Host `aarch64-apple-darwin` `libmgo_mobile_ffi.a` | `38,690,000` bytes (`36.90 MiB`) | N/A (unlinked archive) | Static archive prior to linker `-dead_strip` |
| iOS `aarch64-apple-ios` `libmgo_mobile_ffi.dylib` | `7,491,792` bytes (`7.14 MiB`) | `5,551,384` bytes (`5.29 MiB`) | Real `aarch64-apple-ios` release build |
| iOS `aarch64-apple-ios` `libmgo_mobile_ffi.a` | `37,525,952` bytes (`35.79 MiB`) | N/A (unlinked archive) | Linked by `mobile/ios/MgoApp/project.yml` (Xcode `-dead_strip` removes unused symbols) |

All 8 C-ABI symbols verified exported via `nm -gU target/release/libmgo_mobile_ffi.dylib`:
`_mgo_mobile_start`, `_mgo_mobile_stop`, `_mgo_mobile_base_url`, `_mgo_mobile_discover_peers_json`, `_mgo_mobile_pair_confirm_json`, `_mgo_mobile_send_action_json`, `_mgo_mobile_human_takeover_json`, `_mgo_mobile_string_free`.

## 3. Validation Commands & Observed Outcomes

| # | Command | Outcome | Notes |
|---|---|---|---|
| 1 | `cargo fmt --all -- --check` | **PASS** (`exit 0`) | Formatting clean |
| 2 | `cargo clippy --workspace --all-targets -- -D warnings` | **PASS** (`exit 0`) | 0 warnings |
| 3 | `cargo test --workspace` | **PASS** (`exit 0`) | **88 passed; 0 failed** (`38` `mgo-backends`, `7` `mgo-cli`, `18` `mgo-core`, `5` `mgo-daemon`, `13` `mgo-desktop`, `7` `mgo-mobile-ffi`: 3 unit + 4 real `extern "C"` FFI end-to-end/negative tests) |
| 4 | `cargo run -p mgo-cli -- verify --mock --json` | **PASS** (`exit 0`) | All 8 mock verification checks passed (`is_mock: true`, `ws_active_p95_ms: 0`, `audit_coverage_complete: true`) |
| 5 | `cargo run -p mgo-desktop -- --smoke-mock` | **PASS** (`exit 0`) | `passed: true`, `devices_rendered: 2`, `frames_decoded: 8`, `preemption_verified: true`, `isolation_verified: true` |
| 6 | `cargo build --release -p mgo-mobile-ffi --target aarch64-apple-ios` | **PASS** (`exit 0`) | Built real iOS `libmgo_mobile_ffi.a` (`35.79 MiB`) and `.dylib` (`5.29 MiB` stripped) |
| 7 | `cargo check -p mgo-mobile-ffi --target aarch64-linux-android` | **PASS** (`exit 0`) | Verified Android JNI bridge (`src/jni_bridge.rs`) compiles cleanly with 0 warnings in `mgo-mobile-ffi` |
| 8 | `swiftc -parse mobile/ios/MgoApp/*.swift` & `swiftc -typecheck -sdk iphoneos -target arm64-apple-ios16.0 -import-objc-header mobile/ios/MgoApp/MgoApp-Bridging-Header.h mobile/ios/MgoApp/*.swift` | **PASS** (`exit 0`) | Full syntax + iOS 16 SDK typecheck against C bridging header |
| 9 | `clang -x c -std=c11 -fsyntax-only -Wall -Wextra -Wpedantic` & `-x c++ -std=c++17` on `crates/mgo-mobile-ffi/include/mgo_mobile.h` | **PASS** (`exit 0`) | Strict C11 & C++17 header hygiene verified |
| 10 | XML / Plist / JSON5 manifest parse check across Android, iOS, and HarmonyOS shells | **PASS** (`exit 0`) | All manifests valid |

## 4. Honest Verification Boundaries & Limitations

- **Verified (Host & Cross-Compile)**:
  - `mgo-mobile-ffi` real `extern "C"` lifecycle (start -> loopback base URL -> HTTP health -> LAN Ed25519 discovery -> X25519 mutual-consent pairing -> `pairing != authorization` -> lease-enforced action dispatch -> 0ms human takeover -> human input -> graceful stop), loopback Android mobile-self bridge integration, and null-pointer / invalid-UTF-8 / non-loopback fail-closed safety tests.
  - `aarch64-apple-ios` release build, `aarch64-linux-android` JNI compile check, and full iOS 16 SDK SwiftUI + VideoToolbox `AVSampleBufferDisplayLayer` typecheck against `mgo_mobile.h`.
- **Unverified (`awaiting_hardware`)**:
  - Physical iPhone Xcode `.ipa` signing/install, on-device `AVSampleBufferDisplayLayer` H.264 playback, and Developer Mode C2 XCUITest self-control remain **`awaiting_hardware`**.
  - Android Gradle APK build (`cargo ndk` + Android SDK/NDK) and physical Android device install / `MediaCodec` + `MgoSelfBridgeService` runtime remain **`awaiting_hardware`**.
  - HarmonyOS DevEco Studio `.hap` N-API build and physical HarmonyOS device install / `XComponent` + `MgoSelfBridgeExtension` runtime remain **`awaiting_hardware`**.
- **Size Note**: Default `--release` stripped `.dylib` is `5.29 MiB` (iOS) / `5.67 MiB` (macOS). Enabling size-optimized release flags (`opt-level = "z"`, `lto = "thin"`, `codegen-units = 1`) in mobile release builds will further reduce linked binary footprint toward the 2–4 MiB target.
