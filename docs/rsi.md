# RSI / quality evidence

This repository establishes exact-SHA checks and deterministic mock tests. It does not establish an RSI outcome, production reliability, or measured performance. Each report must distinguish **confirmed** (reproduced) from **plausible** (unverified) review findings. Never fix flaky results by rerun-pass; identify and deterministically resolve or quarantine with reason.

`just check` runs disk and resource preflight, format, clippy with warnings denied, workspace unit and ignored tests, doc/privacy checks, daemon/CLI/MCP builds, and loopback subprocess contracts for daemon, stdio, browser/HTTP, CLI, MCP, failure injection, disk preflight, and deterministic resource-policy checks. CI records the triggering commit SHA and a merge-candidate job on the PR synthetic merge commit. These checks prove only source and mock behavior. The device suite is explicitly opt-in and must never use a real account or cause message/data changes.

The independent frozen-head review at `a41ceb7e81763d555ded06b949992747e20d657c` confirmed ten defects. The follow-up increment adds focused regressions for typed-before-redaction dispatch, explicit dequeue outcomes, post-dispatch expiry/takeover reporting, device/actor identity, key-text privacy, exact stdio output, bounded reads/timeouts/closure, honest capabilities, stale-action no-side-effect proof, and CLI release fencing. See `../evidence/review-fixes-a41ceb7.md`. Old-head failures are retained as review evidence; new-head passes are recorded with exact commands. No result was converted to a pass by rerunning until it passed.

## Machine performance red line (2026-12-06)

The temporary per-bot cap of three active code agents/workers was explicitly lifted on 2026-12-06. There is currently **no numeric agent cap**, but agents must still be started conservatively because cross-bot activity shares this machine. An owner release permits gradual resumption; it does not waive any resource check below.

### Ownership and single heavy slot

- Each worker owns preflight, job-cap compliance, cooldown, and before/after measurements for its heavy task.
- Before any heavy build/test, the worker inspects `orca worktree ps`, `ps`, load, swap, Data-volume free space, and Orca renderer CPU, then coordinates the machine-wide slot with other active bots. If another heavy task is active or the slot is not confirmed, the worker waits.
- Across the whole machine, at most **1 heavy build/test** may run at any time. Never run parallel full-workspace builds across worktrees. Read-only short commands do not consume the heavy slot.
- Rust defaults are `CARGO_BUILD_JOBS=2` (or `cargo -j 2`) and `RUST_TEST_THREADS=2` / `--test-threads=2`; use one test thread under pressure. Other build systems use two workers. `justfile` exports these caps and CI uses the same caps without parallel full-workspace jobs.

### Pause thresholds

Pause new agents and heavy tasks when any of the following is observed:

- 1-minute load **>8 on two consecutive checks**. The local preflight keeps bounded history in `target/mgo-resource-state.json`; a single high sample is recorded but is not a paired breach.
- **Abnormal memory pressure**. For the Phase 0 macOS check this means `memory_pressure -Q` reports system-wide memory free **<10%**, or the tool otherwise reports abnormal pressure.
- Swap used **>75%** and net increase **>=256 MiB over at least 5 minutes**.
- Data-volume free space **<20 GiB**.
- Orca renderer sustained **>80% of one core while build fan-out remains**. The preflight uses process CPU when the renderer is identifiable; `MGO_ORCA_RENDERER_PERCENT` can supply an observed value when process naming does not expose it.

Safely pause owned work when possible; otherwise record the reason and wait. Never force-kill Orca, system processes, or another bot's processes. Resume only after the blocking condition clears, the single slot is reconfirmed, and the cooldown is satisfied.

### Preflight, CI mode, and cooldown

Before heavy work, run capacity and performance preflight together:

```sh
MGO_TASK_BUDGET_MIB=<measured-budget> python3 scripts/check_disk.py
python3 scripts/check_resources.py
```

`scripts/check_resources.py` records load, swap usage, Data free space, active heavy-process count, Orca renderer CPU, and configured job caps. Local mode fails closed on missing required macOS metrics, another heavy process, a paired load breach, or any active pause threshold. `orca_renderer_percent: null` means the renderer is not identifiable or no renderer process was observed; it is optional evidence, not zero and not a missing required metric. Hosted CI sets `MGO_RESOURCE_MODE=ci`; that mode still rejects job caps above two but skips host-load thresholds so shared-runner load does not make CI flaky.

After a heavy task, cool down **2–5 minutes** before starting the next heavy task. A single `just check` invocation is one heavy task with sequential stages; it does not authorize another worktree to build concurrently.

### Required RSI metrics and cleanup boundary

Every heavy-task record includes before/after 1/5/15-minute load, swap used/total, Data free space, active heavy-process count, configured and observed peak parallel jobs, duration, cooldown, and whether UI/input stutter was observed. Missing measurements are `unknown`, never zero. Reduce concurrency after a threshold breach.

At stage end, clean only temporary artifacts created by that task and no longer needed after evidence retention. Never auto-delete active `target/`, source, Git/worktrees, evidence, unfinished work, emo content, or Orca content. The disk and temporary-artifact rules below remain in force.

## Disk and temporary-artifact reliability control

The emo incident figures (about 104 GB temporary accumulation, about 1.3 GiB remaining on the Data volume, and ENOSPC affecting Orca command startup) are **reported input**, not independently verified mgo evidence. They motivate this preventive control, not a performance or capacity claim about mgo.

Phase 0 acceptance requires:

1. Before every heavy build/test/download/stage, run `MGO_TASK_BUDGET_MIB=<measured-budget> python3 scripts/check_disk.py`. The task budget must be derived from observed free space, measured artifact/temp peak and expected growth; there is no invented universal threshold. Preflight reserves twice the task budget as a rounded-up high watermark and fails closed below it. Record the derivation.
2. Each task records the temporary-copy owner, byte/MiB budget, retention period, cleanup owner and permitted evidence destination before creating copies. Default temporary-copy retention is task end: retain evidence first, then remove only temporary copies personally created for that task and no longer needed.
3. Never default-delete user data, project sources, Git/worktrees, `target/`, or evidence. Cleanup outside task-created temporary copies requires explicit owner authorization. emo-related cleanup additionally requires explicit authorization from `bot:emo`; Orca content must never be cleaned by mgo. State exactly what was and was not removed.
4. On ENOSPC or watermark breach, stop starting new tasks/stages and generating new files, preserve available facts, and report the blocker. Do not create more temporary artifacts while diagnosing.

Required metrics per task/observation window: temporary peak bytes, before/after free-space delta, over-budget count, overdue-unremoved count, ENOSPC/blocking events, evidence-retention compliance rate, and authorized-cleanup count. Missing measurements are `unknown`, never zero. `evidence/disk-governance.md` records the Phase 0 task declarations and observations.
