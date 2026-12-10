# mgo HarmonyOS Phone, Tablet & Desktop (`2in1`) Shell

Clean-room Apache-2.0 / MIT HarmonyOS Stage Model package powered by the shared Rust core (`crates/mgo-mobile-ffi` -> `libmgo_mobile_ffi.so` via C N-API glue `entry/src/main/cpp/mgo_napi.c`).

## Unified Phone + Tablet + HarmonyOS Desktop / PC (`2in1`) Support

- **`deviceTypes: ["phone", "tablet", "2in1"]`** in [`entry/src/main/module.json5`](entry/src/main/module.json5): the exact same lean ArkTS + Rust package runs natively on HarmonyOS smartphones, tablets, and HarmonyOS Desktop / PC (`2in1`) machines without Flutter, Electron, or React Native bloat.
- **Responsive Multi-Device Desktop Grid** ([`entry/src/main/ets/pages/Index.ets`](entry/src/main/ets/pages/Index.ets)): automatically switches to a side-by-side sidebar + multi-device `Grid` mirror workspace on wide (`>= 840vp`) `2in1`/desktop windows while staying compact on phones.
- **Desktop Mouse, Scroll & Keyboard + Touch 0ms Preemption**: handles `onTouch`, `onMouse` (hover/press/drag/release), `onAxisEvent` (scroll wheel / trackpad), and `onKeyEvent` (physical keyboard) over live sessions (`POST /api/v2/sessions` -> `activeSessionId` -> `mgoMobileSendActionJson` / `mgoMobileHumanTakeoverJson`).
- **Direction C3 On-Device Self-Control**: wires [`MgoSelfBridgeExtension.ets`](MgoSelfBridgeExtension.ets) (`127.0.0.1:17333` loopback-only Accessibility Extension).

## Hardware Verification Status

- Shared Rust FFI core (`crates/mgo-mobile-ffi`) + C11 N-API glue syntax & manifest validation: verified on host.
- DevEco Studio `.hap` compilation and physical HarmonyOS Phone / Tablet / **HarmonyOS Desktop (`2in1`)** installation & live runtime: **`awaiting_hardware`**.
