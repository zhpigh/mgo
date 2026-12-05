# Phase 0 evidence (2026-12-06)

- Initial review commit: `b9d2ca5e49129cdfe917ac3ac2ef05dce8d92e94`; updated exact head is recorded in PR #2 and the final worker report after protocol/disk-governance changes.
- Tool versions: rustc 1.98.0 (88d9e12ae 2026-08-18), cargo 1.98.0 (797e8a9bc 2026-08-05), just 1.59.0, Python 3.11.9.
- `MGO_TASK_BUDGET_MIB=2048 just check`: passed after updates; fmt, clippy `-D warnings`, 6 unit tests, doc/privacy checks, daemon build, loopback integration smoke and deterministic disk preflight tests.
- Preflight output before final check: 95,052 MiB free vs 4,096 MiB required; after final check: 94,859 MiB free. The 2,048 MiB stage budget was operator-supplied after measuring the existing 159 MiB `target/` and expected rebuild headroom; it is not a universal threshold. See `disk-governance.md` for ownership, retention, cleanup and metrics.
- Loopback smoke confirmed lease acquisition, mock action execution, takeover response and rejection of a late action. The action wire shape is now `{"action":"tap","params":{"x":10,"y":20}}`; an earlier manual probe with nested `{"tap":{...}}` was rejected, and this was fixed with a real subprocess regression test.
- Initial `just check` exposed a hanging daemon unit test caused by a listener/accept deadlock; the invalid network fixture was removed and a real subprocess loopback integration test added. No rerun-pass fix was used.
- Device probe: adb/scrcpy/emulator not found. No physical device established; model/OS/build/backend versions unavailable. No real account/message/data-changing tests.
- Claim level: L0 implementation and L1 mock/sandbox only. Real input/frame/UI-tree/takeover/performance unverified. iPhone/HarmonyOS experimental/unverified.
- Remaining risks: production MCP handshake and daemon-connected CLI are not implemented; desktop is a nonfunctional visual stub; backend cancellation cannot interrupt a blocking backend; no real-device or latency evidence.

## File lifecycle

- Retained: all mgo sources/docs/tests/evidence, existing `target/` (159 MiB observed, not removed), `.agent/`, Git/worktree state.
- Removed: only task-created `scripts/__pycache__/check_disk.cpython-311.pyc` (2,493 bytes), its empty directory, and `pr-body.md` / `pr-evidence-comment.md` after their content was posted to PR #2 and evidence retained. The disk preflight test now disables bytecode writes.
- No emo or Orca artifacts were inspected, modified, or removed. No existing build or temporary data was cleaned.
