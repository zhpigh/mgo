# RSI / quality evidence

This repository establishes initial exact-SHA checks and deterministic mock tests. It does not establish an RSI outcome, production reliability, or measured performance. Each report must distinguish **confirmed** (reproduced) from **plausible** (unverified) review findings. Never fix flaky results by rerun-pass; identify and deterministically resolve or quarantine with reason.

`just check` runs disk preflight, format, clippy, workspace unit tests, ignored tests, doc consistency checks, privacy checks and a loopback subprocess smoke. CI uses the triggering commit SHA and a merge-candidate job on PR synthetic merge commit. The checks prove only source and mock behavior. Device suite is explicitly opt-in and must never use a real account or cause message/data changes.

## Disk and temporary-artifact reliability control

The emo incident figures (about 104 GB temporary accumulation, about 1.3 GiB remaining on the Data volume, and ENOSPC affecting Orca command startup) are **reported input**, not independently verified mgo evidence. They motivate this preventive control, not a performance or capacity claim about mgo.

Phase 0 acceptance requires:

1. Before every heavy build/test/download/stage, run `MGO_TASK_BUDGET_MIB=<measured-budget> python3 scripts/check_disk.py`. The task budget must be derived from observed free space, measured artifact/temp peak and expected growth; there is no invented universal threshold. Preflight reserves twice the task budget as a rounded-up high watermark and fails closed below it. Record the derivation.
2. Each task records the temporary-copy owner, byte/MiB budget, retention period, cleanup owner and permitted evidence destination before creating copies. Default temporary-copy retention is task end: retain evidence first, then remove only temporary copies personally created for that task and no longer needed.
3. Never default-delete user data, project sources, Git/worktrees, `target/`, or evidence. Cleanup outside task-created temporary copies requires explicit owner authorization. emo-related cleanup additionally requires explicit authorization from `bot:emo`; Orca content must never be cleaned by mgo. State exactly what was and was not removed.
4. On ENOSPC or watermark breach, stop starting new tasks/stages and generating new files, preserve available facts, and report the blocker. Do not create more temporary artifacts while diagnosing.

Required metrics per task/observation window: temporary peak bytes, before/after free-space delta, over-budget count, overdue-unremoved count, ENOSPC/blocking events, evidence-retention compliance rate, and authorized-cleanup count. Missing measurements are `unknown`, never zero. `evidence/disk-governance.md` records the Phase 0 task declaration and observations.
