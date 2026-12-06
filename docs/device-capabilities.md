# Device capability matrix (2026-12-06)

| Platform / backend | L0 code path | L1 mock/sandbox | L2 named device | L3 recurring device CI | L4 released support | Current claim |
|---|---|---|---|---|---|---|
| Android mock contract | Yes | Yes | No | No | No | Deterministic device-level actions, failure injection, no real transport |
| Android ADB probe | Yes | Yes (probe/state-machine tests only) | No | No | No | Read-only tool/device probe; no input, frames, or UI tree |
| Android scrcpy | Detection only | No | No | No | No | Unverified; no transport implementation |
| Browser observation console | Yes | Yes (loopback HTTP contracts) | No | No | No | Mock state mirror and human/AI controls; no frame stream |
| iPhone | No | No | No | No | No | Experimental / unverified |
| HarmonyOS | No | No | No | No | No | Experimental / unverified |

L0 means a code path exists; L1 means mock/sandbox contracts pass; L2 requires named-device and OS evidence; L3 requires recurring device regression; L4 requires released support. Tool presence is not capability proof. Mock coordinates and actions do not establish physical-device capability. Latency values in the source plan are targets only, not measurements. Device inventory probe results and limitations are in `../evidence/device-probe.md`.
