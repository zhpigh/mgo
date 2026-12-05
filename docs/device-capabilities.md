# Device capability matrix (2026-12-05)

| Platform / backend | L0 code path | L1 mock/sandbox | L2 named device | L3 recurring device CI | L4 released support | Current claim |
|---|---|---|---|---|---|---|
| Android ADB probe | Yes | Yes (state machine mock only) | No | No | No | Probe-only, no input, frames or UI tree |
| Android scrcpy | Detection only | No | No | No | No | Unverified |
| iPhone | No | No | No | No | No | Experimental / unverified |
| HarmonyOS | No | No | No | No | No | Experimental / unverified |

L0 means code path exists; L1 means mock/sandbox passes; L2 requires named device and OS evidence; L3 requires recurring regression suite; L4 requires released support. Tool presence is not capability proof. Latency values in the source plan are targets only, not measurements. Device inventory probe results and limitations are in `../evidence/device-probe.md`.
