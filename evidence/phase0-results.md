# Phase 0 evidence (2026-12-06)

- Implementation commit pushed for review: `b5000cf` (full SHA recorded in PR/check evidence).
- Tool versions: rustc 1.98.0 (88d9e12ae 2026-08-18), cargo 1.98.0 (797e8a9bc 2026-08-05), just 1.59.0, Python 3.11.9.
- `just check`: passed; fmt, clippy `-D warnings`, 6 unit tests, doc check, privacy check, daemon build, loopback integration smoke.
- Loopback smoke confirmed lease acquisition, takeover response and rejection of a late action. A separate manual probe found `execute` JSON was rejected as `invalid_request` because the enum is externally tagged (`{"op":"execute","Tap":...}`); protocol action ergonomics remain a follow-up.
- Initial `just check` exposed a hanging daemon unit test caused by a listener/accept deadlock; the invalid network fixture was removed and a real subprocess loopback integration test added. No rerun-pass fix was used.
- Device probe: adb/scrcpy/emulator not found. No physical device established; model/OS/build/backend versions unavailable. No real account/message/data-changing tests.
- Claim level: L0 implementation and L1 mock/sandbox only. Real input/frame/UI-tree/takeover/performance unverified. iPhone/HarmonyOS experimental/unverified.
- Remaining risks: production MCP handshake and daemon-connected CLI are not implemented; desktop is a nonfunctional visual stub; backend cancellation cannot interrupt a blocking backend; no real-device or latency evidence.
