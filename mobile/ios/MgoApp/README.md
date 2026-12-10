# mgo iOS App Shell (`mobile/ios/MgoApp`)

Ultra-thin native SwiftUI + `AVSampleBufferDisplayLayer` (VideoToolbox hardware H.264) shell linked directly against the shared Rust static library `libmgo_mobile_ffi.a` (`crates/mgo-mobile-ffi`).

- **Unified display name**: `CFBundleDisplayName`, `CFBundleName`, and the SwiftUI navigation title are all strictly lowercase `mgo` (keeping the Xcode target/scheme `MgoApp` intact for build compatibility).
- **Zero Flutter / React Native / third-party Swift package bloat**
- **Hardware H.264 decode** via `AVSampleBufferDisplayLayer` (`CMVideoFormatDescriptionCreateFromH264ParameterSets`)
- **0ms human preemption** on touch (`pointer_down` / `pointer_move` / `pointer_up`) and Takeover button
- **Honest iOS C2 boundary**: standard App Store sandboxes cannot perform background cross-app control; enabling the C2 self-control toggle probes `http://127.0.0.1:8187` (Developer Mode XCUITest `MgoRunnerServer`) and fails closed when absent.

## Build Steps

1. Build the shared Rust core static library for `aarch64-apple-ios`:
   ```bash
   cargo build --release -p mgo-mobile-ffi --target aarch64-apple-ios
   ```
2. Generate the Xcode project and build:
   ```bash
   cd mobile/ios/MgoApp
   xcodegen generate
   open MgoApp.xcodeproj
   ```

## Hardware Verification Status

- Host Rust FFI end-to-end & Swift syntax parse (`swiftc -parse`): verified.
- Physical iPhone app installation & on-device UI run: `awaiting_hardware`.
