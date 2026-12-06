# R1 executor-wait deadline remediation evidence (2026-12-06)

## Scope and provenance

- Repository: `https://github.com/zhpigh/mgo`
- Branch: `zhpigh/mgo-phase0`; PR: <https://github.com/zhpigh/mgo/pull/2>.
- Base branch / base SHA: `master` / `1b10bbe5661cf3290ed180b661acf9483dd52b1a`.
- Reviewed head: `d0625c2af6a1b98d8896881ba01f79f4913dd362`.
- R1 full-gate-tested source commit: `b4ed4b873ce3bfa2189419edb7f50fa0edaeb4a4`.
- Task / dispatch: `task_1fb173a519cd` / `ctx_cc554c3df3de`.
- Independent review: `/Users/zhanping/orca/workspaces/mgo/mgo-phase0-review-d0625c2/docs/reviews/phase0-fresh-review-d0625c2.md`.

This increment addresses only review finding R1 in the existing PR #2 lane. It preserves F1 request/action correlation, F3–F7, exact `300000 ms` TTL coverage, lease/fencing/result semantics, and the prior ten review fixes. No new Phase 0 scope or review cycle was started.

## Finding-to-fix matrix

| Finding | Confirmed defect | Fix | Deterministic regression / proof |
|---|---|---|---|
| R1 | The daemon acquired the serialized executor mutex before starting the action timer. A queued request could wait nine seconds and then receive a fresh ten-second execution budget, finishing after the client's fifteen-second transport deadline; a short-timeout queued request could also expire and execute later. | The action timeout is now one end-to-end deadline established before executor acquisition. A `Mutex<bool>` plus `Condvar` bounds acquisition by that deadline. An expired correlated request is removed from the queue without dispatch and returns `action_deadline_exceeded` with `executed: false`. Once dispatched, the backend receives only the remaining budget. Human input uses the same bounded acquisition and remaining-budget rule. | `mgo-core::tests::queued_action_deadline_expires_without_execution`; `mgo-protocol::tests::queue_deadline_error_explicitly_reports_not_executed`; `mgo-client::tests::transport_timeout_outlives_the_end_to_end_action_deadline`; CLI delayed-mock contracts for a 1,000 ms queued request that never executes and two 10,000 ms requests where the second returns `backend_timeout` before the old fifteen-second client deadline. |

The client transport timeout remains `max(3s, action_timeout) + 5s`, so a 10,000 ms action has a 15,000 ms transport deadline beyond the daemon's end-to-end action deadline. `backend_timeout` continues to mean dispatch occurred; `action_deadline_exceeded` explicitly means it did not.

## Lightweight verification

The following checks passed before the full gate and after the final source edit:

- `cargo fmt --all -- --check`
- `git diff --check`
- `PYTHONDONTWRITEBYTECODE=1 python3 -I -c 'import ast, pathlib; ast.parse(pathlib.Path("tests/integration/cli_contract.py").read_text())'`
- `PYTHONDONTWRITEBYTECODE=1 python3 -I scripts/check_docs.py`
- Complete diff inspection of the five source/test/docs files.

Tool versions recorded at 2026-12-06T06:13:07Z:

- rustc `1.98.0 (88d9e12ae 2026-08-18)`
- cargo `1.98.0 (797e8a9bc 2026-08-05)`
- just `1.59.0`
- Python `3.11.9`
- Node `v26.5.0` (available; not required by the check)
- Host: macOS `15.8.1` build `24H32`, Darwin `24.6.0`, arm64, 8 CPUs, 16 GiB RAM

## Authorized full gate

Emo assigned the single machine-wide heavy slot. Fresh disk/resource preflight ran at 2026-12-06T06:13:07Z (14:13:07 CST) and passed:

- Disk: `86,405 MiB` free against `4,096 MiB` required.
- Load: `4.5400/4.7603/5.7593`.
- Swap: `2749.25/4096 MiB` (`67.120%`).
- Memory free: `41%`.
- Data free: `86,404.89 MiB`.
- Active heavy processes: `0`; configured caps: `2`; Orca renderer: `null`.

Exactly one full gate then ran from 2026-12-06T06:13:20Z to 2026-12-06T06:13:55Z (14:13:20–14:13:55 CST), 35 seconds, exit `0`:

```sh
MGO_TASK_BUDGET_MIB=2048 CARGO_BUILD_JOBS=2 RUST_TEST_THREADS=2 CMAKE_BUILD_PARALLEL_LEVEL=2 MAKEFLAGS=-j2 PYTHONDONTWRITEBYTECODE=1 just check
```

The gate's own preflight reported `86,402 MiB` free, load `4.9531/4.8379/5.7686`, swap `67.120%`, memory free `43%`, Data `86,401.81 MiB` free, active heavy processes `0`, caps `2`, renderer `null`, and `ok: true`.

Passed stages and counts:

- Disk and resource preflight: passed.
- `cargo fmt --all -- --check`: passed.
- `cargo clippy --workspace --all-targets -- -D warnings`: passed.
- `cargo test --workspace -- --test-threads=2`: **47 passed, 0 failed, 0 ignored** — backend 6, CLI 2, client 1, core 14, daemon 8, MCP library 4, MCP binary 0, protocol 12.
- Doc tests: 0.
- Ignored selection: 0 tests selected, 47 filtered out.
- Docs check: passed.
- Privacy check: 1 focused redaction test passed; no obvious raw-text print path found.
- Daemon/CLI/MCP build: passed.
- All eight integration/preflight scripts passed: daemon smoke, stdio contract, mock/HTTP contract, CLI contract, MCP contract, failure injection, disk preflight tests and resource preflight tests.

The monitor recorded maximum `rustc` jobs `2`, linker drivers `1`, aggregate compiler jobs `3` (two `rustc` plus one `clang` linker child), build tools `4`, and `just` processes `1`. The captured peak compiler sample identifies the mgo process tree as one `just`, one Cargo process, and two `rustc` processes. The system-wide monitor also recorded `max_cargo_processes: 2`; it does not retain that transient second-Cargo sample, so attribution or exclusion of a brief external Cargo process cannot be established from the counter alone. No second `just` was observed, and both immediate before/after resource checks reported zero active heavy processes.

## After-sample and retention

The after-sample began at 2026-12-06T06:13:59Z (14:13:59 CST). Disk reported `86,371 MiB` free; resource preflight reported load `4.1646/4.6875/5.6768`, swap unchanged at `67.120%`, memory free `46%`, Data `86,371.40 MiB` free, active heavy processes `0`, caps `2`, renderer `null`, and `ok: true`. Disk and resource after checks both exited `0`.

The before/after Data free-space delta was about `-33.50 MiB` (`86,404.89 MiB` to `86,371.40 MiB`; independent disk output changed by `-34 MiB`). This spans mixed task/other-system activity and is not attributed solely to mgo. No redline failed, no ENOSPC/blocking event was observed, and no cleanup was performed.

Raw evidence is retained in `target/`:

- `mgo-r1-just-check-061320-67550.log`
- `mgo-r1-heavy-monitor-061320-67550.json`
- `mgo-r1-heavy-time-061320-67550.txt`
- `mgo-r1-heavy-summary-061320-67550.txt`
- `mgo-r1-disk-before-061307.txt`
- `mgo-r1-resource-before-061307.json`
- `mgo-r1-resource-before-061307.err`
- `mgo-r1-host-before-061307.txt`
- `mgo-r1-versions-061307.txt`
- `mgo-r1-ps-before-061307.txt`
- `mgo-r1-preflight-status-061307.txt`
- `mgo-r1-disk-after-061359.txt`
- `mgo-r1-resource-after-061359.json`
- `mgo-r1-resource-after-061359.err`
- `mgo-r1-host-after-061359.txt`
- `mgo-r1-ps-after-061359.txt`
- `mgo-r1-after-status-061359.txt`

## Preservation and capability boundary

- No real device, credential, account, message or data-changing operation was performed.
- No merge, release or publish was performed.
- No source, Git/worktree, `.agent`, `target`, bytecode or evidence was cleaned or deleted; all raw artifacts remain in place.
- The result is L0 implementation and L1 deterministic mock/sandbox evidence only. Real Android input, frames, UI tree, ADB/scrcpy transport, named-device takeover, latency and production security remain unverified. iPhone and HarmonyOS remain experimental/unverified.
