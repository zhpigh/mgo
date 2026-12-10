# Evidence: Shared Rust Mobile Core (`crates/mgo-mobile-ffi`) + Ultra-Thin Native Mobile & HarmonyOS Desktop Shells

- **Date**: 2026-12-11
- **Branch**: `feat/v2-mobile-ffi-and-apps`
- **Base Commit SHA**: `cc263c0` (`origin/master` with 3-OS CI)
- **Host Environment**:
  - OS: `macOS 15.8.1` (`Build 24H32`, `arm64`)
  - Toolchains: `rustc 1.98.0 (88d9e12ae 2026-08-18)`, `cargo 1.98.0 (797e8a9bc 2026-08-05)`, `Apple Swift 6.2.4` (`swiftc`), `clang`, `just`
  - Installed mobile Rust targets: `aarch64-apple-ios`, `aarch64-linux-android`
- **Scope Isolation**: Adds `crates/mgo-mobile-ffi`, updates root `Cargo.toml` workspace members, adds thin native shells under `mobile/ios/MgoApp/`, `mobile/android/`, and `mobile/harmonyos/` (Phone + Tablet + HarmonyOS Desktop `2in1`), plus this evidence report. Zero overlap with PR #36 (`crates/mgo-backends/src/{windows,linux,android,ios}.rs`, `.github/workflows/ci.yml`, `docs/phase1-matrix.md` untouched).

## 1. Architecture, Review Blocker Fixes & License Audit

- **Shared Rust Core (`crates/mgo-mobile-ffi`, `crate-type = ["rlib", "staticlib", "cdylib"]`)**:
  - Embeds `mgo-core`, `mgo-daemon`, and `mgo-backends` (`MobileSelfBackend` + `RemotePeerBackend` ChaCha20-Poly1305 AEAD peer mesh + Ed25519 LAN UDP discovery) with zero protocol duplication.
  - **UAF & Double-Free Proof Handle Registry**: `MgoMobileHandle` pointers are non-zero monotonic registry IDs backed by a global thread-safe `RwLock<HashMap<usize, Arc<MobileInstance>>>` (`HANDLE_REGISTRY`), eliminating use-after-free and double-free even when concurrent Swift/Kotlin/ArkTS threads race with `mgo_mobile_stop`.
  - **LAN Auto-Discovery Default**: When `enable_lan_discovery: true` is passed without an explicit `peer_bind_addr`, `build_daemon_config` automatically binds an ephemeral LAN peer listener (`0.0.0.0:0`) so `mgo-daemon` spawns the Ed25519 UDP discovery listener & beacon.
  - **Exact JNI UTF-16 Bridge (`src/jni_bridge.rs`, `#[cfg(target_os = "android")]`)**: Uses JNI UTF-16 slots (`NewString` / `GetStringLength` / `GetStringChars` / `ReleaseStringChars`) instead of Java Modified UTF-8 (CESU-8), preserving emoji/astral CJK cleanly.
- **Native Shell Hardening & HarmonyOS Desktop (`2in1`)**:
  - **iOS (`mobile/ios/MgoApp/`)**: `MgoHandleBox` + serial `ffiQueue` with zero `self` capture inside `deinit`, VideoToolbox `AVSampleBufferDisplayLayer`, and honest Developer Mode C2 XCUITest status toggle.
  - **Android (`mobile/android/`)**: Disjoint Gradle `sourceSets` via `syncSelfBridge` `Copy` task (zero overlapping directories), `ReentrantReadWriteLock`-synchronized `MgoNativeBridge.kt`, and `MirrorSurfaceView.kt` preserving `cachedConfig` (SPS/PPS) across `surfaceDestroyed`/`surfaceCreated` and replaying `BUFFER_FLAG_CODEC_CONFIG` on codec start.
  - **HarmonyOS Phone, Tablet & Desktop / PC (`2in1`) (`mobile/harmonyos/`)**:
    - C11 N-API glue (`entry/src/main/cpp/mgo_napi.c` + `CMakeLists.txt`) exporting all 7 symbols declared in `index.d.ts` directly over `crates/mgo-mobile-ffi/include/mgo_mobile.h`.
    - `module.json5` declares `"deviceTypes": ["phone", "tablet", "2in1"]` for unified HarmonyOS Phone, Tablet, and Desktop PC deployment.
    - `Index.ets` wires real `/api/v2/sessions` lifecycle (`activeSessionId` + `activeSessions`), responsive `>= 840vp` HarmonyOS Desktop side-by-side multi-device mirror `Grid`, and 0ms human preemption via touch (`onTouch`), desktop mouse hover/click/drag (`onMouse`), scroll (`onAxisEvent`), and physical keyboard (`onKeyEvent`).
- **License Audit (`cargo metadata --format-version 1`)**:
  - **0 GPL/AGPL-only crates**.

## 2. Binary Size & Exported Symbol Measurements

| Target / Artifact | Unstripped Size | Stripped Size (`strip -x`) | Notes |
|---|---|---|---|
| Host `aarch64-apple-darwin` `libmgo_mobile_ffi.dylib` | `8,006,640` bytes (`7.64 MiB`) | `5,943,896` bytes (`5.67 MiB`) | Default `--release` profile (prior to `opt-level = "z"` / LTO) |
| Host `aarch64-apple-darwin` `libmgo_mobile_ffi.a` | `38,690,000` bytes (`36.90 MiB`) | N/A (unlinked archive) | Static archive prior to linker `-dead_strip` |
| iOS `aarch64-apple-ios` `libmgo_mobile_ffi.dylib` | `7,491,792` bytes (`7.14 MiB`) | `5,551,384` bytes (`5.29 MiB`) | Real `aarch64-apple-ios` release build |
| iOS `aarch64-apple-ios` `libmgo_mobile_ffi.a` | `37,525,952` bytes (`35.79 MiB`) | N/A (unlinked archive) | Linked by `mobile/ios/MgoApp/project.yml` (Xcode `-dead_strip`) |

## 3. Validation Commands & Observed Outcomes (Post-Rebase onto `cc263c0`)

| # | Command | Outcome | Notes |
|---|---|---|---|
| 1 | `cargo fmt --all -- --check` | **PASS** (`exit 0`) | Formatting clean |
| 2 | `cargo clippy --workspace --all-targets -- -D warnings` | **PASS** (`exit 0`) | 0 warnings |
| 3 | `cargo test --workspace` | **PASS** (`exit 0`) | **103 passed; 0 failed** (`50` `mgo-backends`, `7` `mgo-cli`, `18` `mgo-core`, `5` `mgo-daemon`, `13` `mgo-desktop`, `10` `mgo-mobile-ffi`: 4 unit + 6 real `extern "C"` FFI end-to-end/concurrency/LAN/negative tests) |
| 4 | `cargo run -p mgo-cli -- verify --mock --json` | **PASS** (`exit 0`) | All 8 mock verification checks passed (`is_mock: true`, `ws_active_p95_ms: 1`, `audit_coverage_complete: true`) |
| 5 | `cargo run -p mgo-desktop -- --smoke-mock` | **PASS** (`exit 0`) | `passed: true`, `devices_rendered: 2`, `frames_decoded: 6`, `preemption_verified: true`, `isolation_verified: true` |
| 6 | `cargo check --target aarch64-linux-android -p mgo-mobile-ffi` | **PASS** (`exit 0`) | Verified JNI UTF-16 bridge (`src/jni_bridge.rs`) compiles cleanly |
| 7 | `cargo check --target aarch64-apple-ios -p mgo-mobile-ffi` | **PASS** (`exit 0`) | Verified `aarch64-apple-ios` target compiles cleanly |
| 8 | `swiftc -parse mobile/ios/MgoApp/*.swift` & `swiftc -typecheck -sdk iphoneos -target arm64-apple-ios16.0 -import-objc-header mobile/ios/MgoApp/MgoApp-Bridging-Header.h mobile/ios/MgoApp/*.swift` | **PASS** (`exit 0`) | Full syntax + iOS 16 SDK typecheck against C bridging header |
| 9 | `clang -std=c11 -fsyntax-only -Wall -Wextra -Werror` on `mobile/harmonyos/entry/src/main/cpp/mgo_napi.c` against `mgo_mobile.h` | **PASS** (`exit 0`) | Strict C11 N-API glue check clean (0 warnings) |
| 10 | JSON5/XML/Plist manifest checks (`module.json5` `deviceTypes: ["phone", "tablet", "2in1"]`) | **PASS** (`exit 0`) | All manifests valid |

## 4. Honest Verification Boundaries & Limitations

- **Verified (Host, Cross-Compile & 3-OS CI)**:
  - `mgo-mobile-ffi` real `extern "C"` lifecycle, concurrent multi-thread stop / double-stop UAF immunity, default `enable_lan_discovery: true` ephemeral peer listener, LAN Ed25519 discovery + X25519 mutual-consent pairing, loopback Android self-control bridge integration, and null-pointer / invalid-UTF-8 / non-loopback fail-closed tests.
  - `aarch64-apple-ios` & `aarch64-linux-android` cross-checks, iOS 16 SDK SwiftUI typecheck, and C11 `mgo_napi.c` compile-check.
- **Unverified (`awaiting_hardware`)**:
  - Physical iPhone Xcode `.ipa` signing/install, on-device `AVSampleBufferDisplayLayer` H.264 playback, and Developer Mode C2 XCUITest self-control remain **`awaiting_hardware`**.
  - Android Gradle APK build (`cargo ndk` + Android SDK/NDK) and physical Android device install / `MediaCodec` + `MgoSelfBridgeService` runtime remain **`awaiting_hardware`**.
  - HarmonyOS DevEco Studio `.hap` N-API build and physical HarmonyOS Phone, Tablet, and **HarmonyOS Desktop / PC (`2in1`)** installation & live multi-device / mouse / keyboard / `XComponent` + `MgoSelfBridgeExtension` runtime remain **`awaiting_hardware`**.
