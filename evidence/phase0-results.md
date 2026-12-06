# Phase 0 evidence (2026-12-06)

## Scope and exact revisions

- Base branch / base SHA: `master` / `1b10bbe5661cf3290ed180b661acf9483dd52b1a`.
- Prior independent reviewed/frozen head: `a41ceb7e81763d555ded06b949992747e20d657c`.
- Fresh independent reviewed/frozen head: `63ff8d7be29ecb0cbc6527911ffd2a856a3f8deb`.
- Fix branch: `zhpigh/mgo-phase0`; PR: <https://github.com/zhpigh/mgo/pull/2>.
- Prior full-gate-tested source head: `02eaa7c89b434c4d0f3ed8cbfeb1b48aa5458f01`. Exact-head and merge-candidate CI passed on this source/evidence commit.
- Fresh-review remediation full-gate-tested source head: `21b3006be0d270865251e01acf1eea5b6a854338`. Verified evidence-only head before this CI-evidence docs correction: `1f87748d25a4017e038de3d524a8ee8efd8fe7f5`. PR workflow <https://github.com/zhpigh/mgo/actions/runs/47615098998> passed exact `head-check` and synthetic-merge `merge-candidate`; push workflow <https://github.com/zhpigh/mgo/actions/runs/47615096347> passed exact `head-check`, with `merge-candidate` skipped for the push event.
- Verified evidence-only head before the 63ff8d7 docs-only correction: `2ade815f121c6848561ea8e6c36d62972fe83ff2`. PR workflow <https://github.com/zhpigh/mgo/actions/runs/47611818887> passed exact `head-check` and synthetic-merge `merge-candidate`; push workflow <https://github.com/zhpigh/mgo/actions/runs/47611814618> passed exact `head-check`, with `merge-candidate` skipped for the push event.
- Fresh-review remediation task / dispatch: `task_8b7fecb82611` / `ctx_6cfed827b0d4`.
- Prior resumed task / dispatch: `task_45abae1a210e` / `ctx_b0da1a613e13`.
- Resumed worker Orca session: `8eb87631-e795-4e48-acba-b2906aa637bb`.
- Previous checkpoint task / dispatch / session: `task_a1a9cf8cd204` / `ctx_3863366d9b88` / `98163982-be3e-4fe1-93b6-9ad1a8c76e7e`. Its recorded results are retained below as a prior checkpoint, not final verification of the resumed head.

## Performance-release observations

These are observations, not universal baselines and not measured mgo performance:

- Owner-reported 2026-12-06 00:49 CST: load about `19/34/51`, swap about `1.92 GiB/3 GiB`, Data about `137 GiB` free, prior six-`rustc` fan-out, and mgo heavy work paused.
- Resume observation at 01:22 CST: load `3.00/2.42/7.44`, swap `1854.75/3072 MiB`, Data about `136 GiB` free, Orca renderer about `0.9%` of one core, and no cargo/rustc/heavy test observed.
- Coordinator status at 01:24 CST: the Orca desktop renderer had exited normally and the headless runtime remained alive. `ANECompilerService` was about `97%` of one core, but it is another system process and was not handled or killed.
- Worker preflight at 01:26:58 CST: load `3.45/3.08/6.32`, swap `1854.75/3072 MiB` (60.4%), Data `139,299 MiB` free, system-wide memory free `56%`, active heavy processes `0`, configured Cargo/test/CMake caps `2`, and Orca renderer metric unavailable (`null`, not zero). Disk preflight required `4,096 MiB` against the measured `2,048 MiB` task budget.

The performance policy and deterministic resource-policy tests are recorded in `../docs/rsi.md` and `../tests/integration/resource_preflight_test.py`.

A lightweight preflight at 2026-12-06 02:17:15 CST failed closed before any heavy action. Disk reported `144,193 MiB` free against the `4,096 MiB` watermark, and formatting/diff/docs checks passed. Resource preflight reported swap `4972.56/6144 MiB` (80.93%), up `3181.81 MiB` over at least five minutes, load `5.64/5.05/9.17`, memory free `47%`, Data `144192.84 MiB` free, active heavy processes `0`, and pause reason `swap 80.9% is above 75% and rose 3181.8 MiB over at least 5 minutes`. Emo also reported that PR #8 occupied the single machine-wide heavy slot. Both blockers remained in force; no heavy command, commit, push, CI run, merge, release, device contact or cleanup was performed.

After the coordinator's Phase 0 priority handoff, a refreshed lightweight preflight at 2026-12-06 13:05:56 CST passed with explicit caps `2`: load `2.65/3.17/4.95`, swap `2692.31/4096 MiB` (65.73%) with no qualifying five-minute delta, Data `93609.34 MiB` free, memory free `56%`, active heavy processes `0`, and no pause reasons. Disk preflight reported `93609 MiB` free against `4096 MiB` required. This host observation is not slot authorization: the pending emo request remains the gate, and no heavy command started without explicit assignment. Lightweight deterministic `resource_preflight_test.py` and `disk_preflight_test.py` also passed after the resume.

## Resumed heavy-check attempts

- First resumed heavy attempt started and ended at 2026-12-06 01:30:39 CST (0 seconds). `MGO_TASK_BUDGET_MIB=2048 just check` passed disk/resource preflight, then failed deterministically at `cargo fmt --all -- --check` because the expired-lease regression in `crates/mgo-core/src/lib.rs` needed a three-line `acquire_ai` call. No clippy, test, build or integration stage ran. The formatting was corrected, and lightweight `cargo fmt --all -- --check` plus `git diff --check` then passed. This was not converted to a pass by rerun-pass; the cause was fixed before the next full check.
- First-attempt after-sample at 01:30:39 CST: load `2.05/2.54/5.32`, swap `1838.75/3072 MiB` (59.86%), Data `139,066 MiB` free, memory free `56%`, active heavy processes `0`, observed peak compiler jobs `0`, and peak build-tool processes `1` (`cargo fmt` only). The single heavy slot was reported released to emo with these metrics; the required cooldown elapsed at 01:32:39 CST before the slot was requested again.
- Second resumed heavy attempt ran at 2026-12-06 01:33:23–01:33:29 CST (6 seconds) with `MGO_TASK_BUDGET_MIB=2048 just check`. Disk/resource preflight, `cargo fmt --all -- --check`, clippy with warnings denied and workspace-test compilation passed. The `mgo-protocol` test selection then reported 8 passed / 1 failed: `invalid_lease_ttl_is_rejected_without_state_change`. The protocol's core-level assertion showed that `mgo-core::Controller::acquire_ai(Duration::from_millis(u64::MAX), ...)` returned a lease instead of `InvalidAction`; zero TTL was already rejected, but the core had no maximum TTL bound and the platform's `Instant::checked_add` did not overflow for that value. Raw logs are retained at `../target/mgo-just-check-49906.log`.
- Second-attempt preflight at 01:33:23 CST: load `1.95/2.23/4.70`, swap `1814.75/3072 MiB` (59.07%), Data `139053.71 MiB` free, memory free `53%`, active heavy processes `0`, and configured Cargo/test/CMake caps `2`. After-sample at 01:33:29 CST: load `2.12/2.26/4.70`, swap `1790.75/3072 MiB` (58.29%), Data `139053.31 MiB` free, memory free `59%`, active heavy processes `0`; the separate disk preflight reported `139060 MiB` free. Raw samples are retained at `../target/mgo-resource-after-49906.json` and `../target/mgo-disk-after-49906.txt`.
- TTL remediation: `mgo-core` owns `MAX_LEASE_TTL_MS = 300_000` and `acquire_ai` rejects zero, above-maximum and extreme durations before mutating state. `mgo-protocol` imports the same constant rather than keeping a duplicate. The focused core regression `lease_ttl_bounds_are_enforced_without_state_change` checks zero, maximum-plus-one and `u64::MAX` millisecond durations, then verifies ownership remains Idle with no lease. This regression passed in the final resumed full gate (38 workspace unit tests passed).
- Peak-jobs investigation: the old monitor reported `max_compiler_jobs: 3` and `max_build_tools: 4`, but it counted `rustc`, `cc`, `c++`, `clang` and `clang++` together and retained no process identities. Its result therefore did not prove Cargo exceeded two concurrent `rustc` jobs; two `rustc` processes plus one linker driver, with Cargo itself making four build-tool processes, was a plausible but unproven classification. The old JSON is retained at `../target/mgo-heavy-monitor-49906.json` and is not replaced or hidden. `justfile` and CI both configure Cargo/build/test/CMake/make at two, the second-attempt resource output confirmed caps `2`, and the command used `--test-threads=2`. The replacement monitor at `../target/mgo-heavy-monitor.py` separately records `rustc`, linker drivers, Cargo and just, including PID/PPID snapshots at peaks. The successful 13:07 run below resolves the classification: maximum `rustc` jobs were `2`; aggregate compiler jobs `3` were two `rustc` processes plus one `clang` linker child; build tools `4` were `just`, Cargo, two `rustc`, and that `clang`. There was no actual `rustc` fan-out above the configured cap.
- Final resumed heavy gate: after emo explicitly assigned the single slot and fresh preflight passed, exactly one `MGO_TASK_BUDGET_MIB=2048 CARGO_BUILD_JOBS=2 RUST_TEST_THREADS=2 CMAKE_BUILD_PARALLEL_LEVEL=2 MAKEFLAGS=-j2 just check` ran at 2026-12-06 13:07:27–13:07:37 CST (10 seconds), exit `0`. It passed disk/resource preflight, format, clippy with warnings denied, all 38 workspace unit tests, ignored-test selection, docs/privacy checks, daemon/CLI/MCP builds, and all seven integration/preflight scripts. Raw command output and exit metadata are retained at `../target/mgo-just-check-130715.log`, `../target/mgo-just-check-130715.exit` and `../target/mgo-heavy-time-130715.txt`.
- Final-run metrics: preflight load `2.48/2.97/4.71`, swap `2692.31/4096 MiB` (65.73%), Data `93604.91 MiB` free, memory free `56%`, active heavy processes `0`; after load `2.61/2.96/4.65`, swap unchanged at `65.73%`, Data `93601.71 MiB` free, memory free `54%`, active heavy processes `0`; separate disk preflight after the run reported `93602 MiB` free. The replacement monitor recorded `max_rustc_jobs: 2`, `max_linker_drivers: 1`, `max_cargo_processes: 1`, `max_just_processes: 1`, with PID/PPID peak evidence at `../target/mgo-heavy-monitor-130715.json`. No UI/input stutter was observed by the worker (`unknown` for independent measurement). Cooldown began at 13:07:37 CST; no other heavy work may start before 13:09:37 CST, and the full 2–5 minute window is to be observed.
- CI for full-gate-tested source head `02eaa7c89b434c4d0f3ed8cbfeb1b48aa5458f01`: push workflow <https://github.com/zhpigh/mgo/actions/runs/47611594363> passed exact `head-check` (merge-candidate skipped for push event); PR workflow <https://github.com/zhpigh/mgo/actions/runs/47611598166> passed both exact `head-check` and synthetic-merge `merge-candidate`. PR #2 remained open and mergeable against `master`; no merge was performed.

## Fresh-review remediation at 63ff8d7

The independent review at `63ff8d7be29ecb0cbc6527911ffd2a856a3f8deb` confirmed F1–F7 and an exact-TTL coverage gap. Remediation adds request-correlated queue draining, an action-aware client transport deadline, fatal HTTP accept-loop termination, loopback Host/Origin/JSON validation, explicit MCP initialization ordering, actor-scoped evidence wording, nullable renderer-metric documentation, and exact `300000 ms` acceptance regressions. The full finding-to-fix matrix and raw-evidence index are in `review-fixes-63ff8d7.md`.

- The first remediation gate at 13:39:35–13:39:37 CST exited `101` at Clippy because the client unit test referenced `mgo_core` without a direct dependency. The test was corrected to use the existing `serde_json` dependency; no manifest dependency was added. Raw output remains at `../target/mgo-just-check-133935.log`.
- Emo initially denied the heavy slot at 13:41:35 and 13:41:39 CST with load1 `22.81 / 21.15`; no heavy command ran. After three consecutive samples below eight (`7.11`, `6.49`, `5.84` at 13:43:40, 13:43:55 and 13:44:10 CST), emo explicitly assigned one slot.
- Fresh preflight at 13:46:01–13:46:02 CST passed: disk `91203 MiB` free against `4096 MiB` required; load `7.9004/9.9541/8.4595`; swap `2758.5/4096 MiB` (67.346%); memory free `43%`; Data `91203.01 MiB` free; active heavy processes `0`; caps `2`; renderer `null`.
- The authorized full gate ran at 13:46:12–13:46:27 CST (15 seconds), exit `0`, with `MGO_TASK_BUDGET_MIB=2048 CARGO_BUILD_JOBS=2 RUST_TEST_THREADS=2 CMAKE_BUILD_PARALLEL_LEVEL=2 MAKEFLAGS=-j2 PYTHONDONTWRITEBYTECODE=1 just check`. It passed format, Clippy with warnings denied, **45 workspace unit tests** (backend 6, CLI 2, client 1, core 13, daemon 8, MCP library 4, MCP binary 0, protocol 11), 0 doc tests, ignored selection, docs/privacy checks, daemon/CLI/MCP builds and all eight integration/preflight scripts. Raw output is at `../target/mgo-just-check-134612.log`.
- The monitor recorded maximum `rustc` jobs `2`, linker drivers `1`, Cargo processes `1`, aggregate compiler jobs `3` (two `rustc` plus one `clang` linker child), and build tools `4`. The mgo peak sample is `19998 just → 20104 cargo → 20109/20110 rustc`; raw PID/PPID evidence is at `../target/mgo-heavy-monitor-134612.json`.
- The 13:46:27 CST after-sample reported load `7.01/9.62/8.37`, swap `67.346%`, memory free `41%` by the host sample (`42%` by the resource script), and Data about `91062 MiB` free. Disk preflight passed. Resource preflight failed closed on another heavy process tree, `20588:just` and `20622:cargo`, which was not the mgo gate (`19998 just`, `20104 cargo`). The failed after-sample is retained at `../target/mgo-resource-after-134612.json` and was reported rather than hidden.
- Emo identified the overlap as the osprey/X PR #32 worker and confirmed its owner stopped that tree at 13:47:50 CST. Heavy work remains held until at least 13:49:50 CST and until fresh preflight and explicit emo release. No outside process was killed.
- The full-gate-tested remediation source commit is `21b3006be0d270865251e01acf1eea5b6a854338`. The evidence-only head `1f87748d25a4017e038de3d524a8ee8efd8fe7f5` passed exact-head CI on push and PR events, and the PR event passed synthetic-merge `merge-candidate`. PR #2 remained `OPEN`, `CLEAN` and `MERGEABLE`; no merge was performed.
- PR #2 item 63 remains open for a new independent exact-head review after this CI-evidence docs correction is pushed and its exact-head/merge-candidate CI completes.

## Implemented mock-only vertical slice

- Rust workspace with core lease/fencing state machine, normalized JSON protocol, Android mock contract backend, read-only Android probe, numeric-loopback JSON-lines daemon, daemon-backed CLI, MCP stdio JSON-RPC server and loopback HTTP browser console.
- MCP implements `initialize`, `notifications/initialized`, `ping`, `shutdown`, `tools/list` and `tools/call` using protocol version `2024-11-05`. Tools remain gated until `initialize` is followed by `notifications/initialized`. The HTTP surface is explicitly an observation/RPC shim, not MCP.
- Browser console is visibly mock-only and exposes Human/AI/Idle, paused/offline state, takeover, human device-level input, AI lease controls and redacted status. It does not render frames or use desktop coordinates/host input.
- Device, session, lease and fence identity are validated across protocol operations. Actor identity is scoped to lease acquisition/reuse; `Execute` and `ReleaseLease` authorize possession of the lease ID/fence/session tuple rather than rechecking actor identity. Lease IDs and fencing tokens are independent. Human input crosses the daemon/backend boundary and invalidates AI work.
- Backend execution is serialized. A post-dispatch takeover/expiry is reported separately from the fact that the backend call executed; cooperative cancellation limitations remain explicit.
- Daemon, HTTP, CLI and client readers are bounded. EOF, timeout, malformed and oversized requests have stable classifications and close resources. HTTP RPC requires a loopback Host, rejects untrusted Origin values and requires JSON content type; same-origin browser UI remains available. Stdio mode binds no TCP listener and keeps stdout protocol-only.
- Android mock mode uses deterministic device-level actions and failure injection. Marker-writing fake `adb`/`scrcpy` commands prove mock scenarios make no real transport calls. Real ADB/scrcpy transport remains unimplemented and unverified.

## Previous worker checkpoint verification

The results in this section were recorded by the previous worker before the performance-release resume. They are retained as historical checkpoint evidence and do not verify the final resumed head. The resumed worker's exact-head verification is recorded separately below after the single heavy check and CI complete.

Tool versions:

- rustc `1.98.0 (88d9e12ae 2026-08-18)`
- cargo `1.98.0 (797e8a9bc 2026-08-05)`
- just `1.59.0`
- Python `3.11.9`
- Node `v26.5.0` (available; not required by the check)
- Host: macOS Darwin 24.6.0 (arm64)

Required full command:

```sh
MGO_TASK_BUDGET_MIB=2048 just check
```

Result: **passed**. Exact stages and outcomes:

- Disk preflight: 141,912 MiB free; 4,096 MiB required (2x the measured 2,048 MiB stage budget).
- `cargo fmt --all -- --check`: passed.
- `cargo clippy --workspace --all-targets -- -D warnings`: passed.
- `cargo test --workspace`: passed, 36 unit tests, 0 failed, 0 ignored; 0 doc tests.
- `cargo test --workspace -- --ignored`: passed, 0 tests selected (36 filtered out).
- `python3 scripts/check_docs.py`: passed; capability levels/platform caveats present.
- `bash scripts/check_privacy.sh`: passed; redaction unit test passed and no obvious raw-text print path was found.
- `cargo build -p mgo-daemon -p mgo-cli -p mgo-mcp`: passed.
- `python3 tests/integration/daemon_smoke.py`: passed; loopback, mock backend, lease, takeover and exact late-action no-side-effect rejection.
- `python3 tests/integration/stdio_contract.py`: passed; no TCP bind, bounded reads, EOF classification and protocol-only stdout.
- `python3 tests/integration/mock_contract.py`: passed; browser mirror, human fencing, privacy and no-real-transport proof.
- `python3 tests/integration/cli_contract.py`: passed; daemon-backed commands, actual fence/session use, stdin privacy and transport errors.
- `python3 tests/integration/mcp_contract.py`: passed; initialize, tools/list, tools/call, fencing and JSON-RPC errors.
- `python3 tests/integration/failure_injection.py`: passed; EOF/timeouts, malformed input, expiry, disconnect/reconnect and restart.
- `python3 tests/integration/disk_preflight_test.py`: passed; missing-budget and watermark-boundary cases.

The ten independent frozen-head review findings and their focused regressions are recorded in `review-fixes-a41ceb7.md`. No result was converted to a pass by rerunning until it passed.

## Device and capability limits

- Prior safe probe (`evidence/device-probe.md`) found no `adb`, `scrcpy` or `emulator`; no physical device was established. Device model, OS/build and backend version remain unavailable.
- No real account, message or data-changing tests were performed.
- Claim level: L0 implementation and L1 mock/sandbox only. Real Android input, frames, UI tree, production mirror, named-device takeover, latency and production security are unverified.
- iPhone and HarmonyOS remain experimental/unverified.
- Backend cancellation cannot interrupt a backend that ignores the cooperative cancellation contract.

## Previous worker checkpoint file lifecycle and disk

- Before the previous increment's heavy checks: 143,439 MiB free; existing `target/` 371,972 KiB (about 363.3 MiB).
- Immediately before the final full check: 141,912 MiB free.
- After the final full check: `df -k` reported 145,316,624 KiB available (about 141,911 MiB); `target/` was 377,020 KiB (about 368.2 MiB).
- The observed free-space change is mixed task/other-system activity and is not attributed solely to mgo. The 2,048 MiB stage budget was operator-supplied after measuring existing build size and expected rebuild headroom; it is not a universal threshold.
- Retained in this increment: all sources/docs/tests/evidence, existing `target/`, `.agent/`, Git/worktree state and pre-existing untracked test bytecode.
- Removed in this increment: nothing. No source, Git/worktree, target, evidence or user data was deleted. No emo or Orca artifact was inspected, modified or removed.
- Historical cleanup from the earlier Phase 0 task is retained in `disk-governance.md`; it is not represented as cleanup performed by this increment.
