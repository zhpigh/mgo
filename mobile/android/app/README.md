# mgo Android App Shell (`mobile/android/app`)

Ultra-thin native Kotlin Android shell (`Activity` + `SurfaceView` + `MediaCodec` H.264 hardware decoder) with zero Flutter, React Native, or Jetpack Compose overhead so the release APK targets ~3–6 MiB.

- **Unified display name**: `android:label="mgo"` on `<application>`, launcher `<activity>`, and accessibility `<service>`, with lowercase `mgo` top heading.
- **Shared Rust Core**: loads `libmgo_mobile_ffi.so` via `MgoNativeBridge.kt`, matching exact zero-dependency JNI symbols in `crates/mgo-mobile-ffi/src/jni_bridge.rs`.
- **Direction C1 On-Device Self-Control**: wires `mobile/android/MgoSelfBridgeService.kt` directly via Gradle `sourceSets` and `AndroidManifest.xml` (loopback `127.0.0.1:17331`).
- **Hardware Video Decode**: `MirrorSurfaceView.kt` feeds H.264 Annex-B frames (`kind 1/2/3`) straight into `MediaCodec` configured on the `SurfaceView` hardware surface (with PNG fallback for `kind 4`).

## Build Steps

1. Cross-compile `libmgo_mobile_ffi.so` for `arm64-v8a` (`aarch64-linux-android`):
   ```bash
   cargo ndk -t arm64-v8a -o mobile/android/app/src/main/jniLibs build --release -p mgo-mobile-ffi
   ```
2. Build APK with Gradle (`cd mobile/android && ./gradlew assembleRelease`).

## Hardware Verification Status

- Rust `mgo-mobile-ffi` host FFI end-to-end + `aarch64-linux-android` JNI compile check: verified.
- Physical Android APK build & on-device run: `awaiting_hardware`.
