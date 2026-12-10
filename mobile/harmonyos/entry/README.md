# mgo HarmonyOS App Shell (`mobile/harmonyos/entry`)

Ultra-thin ArkTS Stage Model shell using `XComponent` (`XComponentType.SURFACE`) + N-API bindings to `libmgo_mobile_ffi.so` (`crates/mgo-mobile-ffi`) and wiring the existing Direction C3 `mobile/harmonyos/MgoSelfBridgeExtension.ets` Accessibility Extension (`127.0.0.1:17333`).

## Layout

- `src/main/module.json5` — Stage Model manifest declaring `EntryAbility`, `MgoSelfBridgeExtension`, and network permissions.
- `src/main/cpp/types/libmgo_mobile_ffi/index.d.ts` — N-API declarations matching `crates/mgo-mobile-ffi/include/mgo_mobile.h`.
- `src/main/ets/bridge/MgoNativeBridge.ets` — ArkTS wrapper around `libmgo_mobile_ffi.so` and `DEFAULT_HARMONY_SELF_PORT`.
- `src/main/ets/pages/Index.ets` — Minimal ArkUI shell with `XComponent` hardware surface, 0ms touch preemption, LAN peer discovery, and 6-digit pairing.

## Hardware Verification Status

- Host Rust FFI end-to-end verification: verified.
- DevEco Studio `.hap` compilation & physical HarmonyOS device install: `awaiting_hardware`.
