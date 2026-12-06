# Device capability matrix (2026-12-06)

| Platform / backend | L0 code path | L1 mock/sandbox | L2 named device | L3 recurring device CI | L4 released support | Current claim |
|---|---|---|---|---|---|---|
| Android mock contract | Yes | Yes | No | No | No | Deterministic device-level actions, failure injection, no real transport |
| Android ADB probe | Yes | Yes (probe/state-machine tests only) | No | No | No | Read-only tool/device probe; no input, frames, or UI tree |
| Android scrcpy | Detection only | No | No | No | No | Unverified; no transport implementation |
| Browser observation console | Yes | Yes (loopback HTTP contracts) | No | No | No | Mock state mirror and human/AI controls; no frame stream |
| macOS desktop native input transport | Yes | Yes (deterministic port regressions with injected permission/geometry/injector fakes) | Owner-host scratch only | No | No | Native CGEvent / AX / IOHID port; compiles for macOS and for Linux (fail-closed `Unsupported`); read-only TCC probe, live main-display geometry, and scratch-confined tap/text/Return injections observed on the owner's macOS 15.8.1 host; no claim of general third-party app control |
| iPhone | No | No | No | No | No | Experimental / unverified |
| HarmonyOS hdc transport | Yes | Yes (deterministic fake connector; no real device) | No | No | No | Real `hdc` transport implemented and compile-proved; not behaviour-verified on HarmonyOS hardware |

The HarmonyOS row describes the `HdcTransport` in `crates/mgo-backend-harmonyos/src/hdc.rs`: discovery, screen observation, touch/key/text input and the device-authorization check are implemented over documented `hdc` commands and exercised by deterministic fake-connector regressions. Trusted pairing, accessibility tree, clipboard and takeover cancellation remain platform blocked. No HarmonyOS host was available, so the row stops at compile-proved plus deterministic tests and makes no L2 claim.

L0 means a code path exists; L1 means mock/sandbox contracts pass; L2 requires named-device and OS evidence; L3 requires recurring device regression; L4 requires released support. The macOS desktop row is Direction A (computer to its own applications), a different deployment mode from phone control; its L2 entry is a scratch AppKit surface the project owns on the owner's host, not an external named device, so no L2 claim is made for arbitrary application control. Tool presence is not capability proof. Mock coordinates and actions do not establish physical-device capability. Latency values in the source plan are targets only, not measurements. Device inventory probe results and limitations are in `../evidence/device-probe.md`; macOS host observations are in `../evidence/phase1-macos-native-transport.md`.
