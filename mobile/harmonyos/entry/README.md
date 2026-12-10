# mgo HarmonyOS App Shell (`mobile/harmonyos/entry`)

Ultra-thin ArkTS Stage Model shell supporting **HarmonyOS Phone, Tablet, and HarmonyOS Desktop / PC (`2in1`)** using `XComponent` (`XComponentType.SURFACE`) + C N-API bindings (`src/main/cpp/mgo_napi.c`) to `libmgo_mobile_ffi.so` (`crates/mgo-mobile-ffi`), wired to the existing Direction C3 [`MgoSelfBridgeExtension.ets`](../MgoSelfBridgeExtension.ets) (`127.0.0.1:17333`).

## Layout

- `src/main/module.json5` & `src/main/resources/base/element/string.json` — Stage Model manifest declaring `deviceTypes: ["phone", "tablet", "2in1"]`, unified lowercase `mgo` label (`$string:app_name`), `EntryAbility`, `MgoSelfBridgeExtension`, and network permissions.
- `src/main/cpp/mgo_napi.c` & `CMakeLists.txt` — C11 N-API glue exporting every symbol declared in `index.d.ts` directly over `crates/mgo-mobile-ffi/include/mgo_mobile.h`.
- `src/main/cpp/types/libmgo_mobile_ffi/index.d.ts` — N-API declarations matching `mgo_napi.c` and `mgo_mobile.h`.
- `src/main/ets/bridge/MgoNativeBridge.ets` — ArkTS wrapper around `libmgo_mobile_ffi.so` and `DEFAULT_HARMONY_SELF_PORT`.
- `src/main/ets/pages/Index.ets` — Responsive ArkUI shell: compact phone stack and `>= 840vp` HarmonyOS Desktop (`2in1`) multi-device side-by-side grid with `XComponent` surfaces, real `/api/v2/sessions` lifecycle (`activeSessionId`), touch + mouse (`onMouse`) + scroll (`onAxisEvent`) + keyboard (`onKeyEvent`) 0ms preemption, LAN peer discovery, and 6-digit pairing.

## Hardware Verification Status

- Host Rust FFI end-to-end verification + C N-API glue check: verified.
- DevEco Studio `.hap` compilation & physical HarmonyOS Phone / Tablet / Desktop (`2in1`) install: `awaiting_hardware`.
