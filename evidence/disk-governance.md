# Phase 0 disk/temp declaration and observation (2026-12-06)

This record concerns only this worker's mgo Phase 0 task. It does not authorize cleanup of existing workspace artifacts.

| Field | Recorded value |
|---|---|
| Task | task_055fbc4c0dcb, mgo Phase 0 |
| Temporary-copy owner | This worker (orca_session_id:9b954280-0a52-4858-a323-4da46e67fd1b) |
| Budget | `MGO_TASK_BUDGET_MIB=2048` for this check stage, derived after measuring the existing 159 MiB `target/` plus expected rebuild headroom and comparing against ~95 GiB free; not a universal fixed threshold |
| Retention | Task end; evidence retained in this repository before any task-created temporary copy is deleted |
| Cleanup owner | This worker, only for temporary copies it personally created and no longer needs |
| Permitted evidence destination | `evidence/phase0-results.md`, `evidence/disk-governance.md`, PR #2 |
| Observed free space | 97,403 MiB before expanded checks; 95,052 MiB before final check; 94,859 MiB after final check |
| Preflight command | `python3 scripts/check_disk.py` with `MGO_TASK_BUDGET_MIB` supplied for each invocation |
| Preflight policy | Fail closed when free space is below 2x task budget (rounded-up high watermark) |
| Existing artifacts removed | None; `target/`, sources, Git/worktree, `.agent/`, prior artifacts untouched |
| Task-created temporary copies removed | `scripts/__pycache__/check_disk.cpython-311.pyc` (2,493 bytes) and its now-empty `scripts/__pycache__/` directory, plus task-created `pr-body.md` and `pr-evidence-comment.md` scratch files after posting their contents to PR #2 and retaining repository evidence; stopped local mock daemon processes created no durable files |
| Retained files | All sources/docs/tests/evidence under this mgo worktree, existing `target/` (159 MiB observed, retained), `.agent/`, and Git/worktree state |

Metrics at final task observation: temporary peak `159 MiB target + 2,493 bytes bytecode` observed (not a continuously sampled peak); before/after free-space delta `-2,544 MiB` (97,403 to 94,859 MiB, mixed task/other-system activity, not attributed solely to mgo); over-budget count `0` against the 2,048 MiB declared stage budget; overdue-unremoved `0` at task end; ENOSPC/blocking events `0` observed in this task; evidence-retention compliance `1/1` retained Phase 0 evidence declaration before cleanup; authorized cleanup count `1` task-owned cleanup operation covering the bytecode cache and PR scratch files. These numbers do not measure the reported emo incident or historical artifacts.

The emo incident figures (~104 GB temporary accumulation, Data volume ~1.3 GiB remaining, ENOSPC affecting Orca startup) are owner-reported context and have not been independently verified here. emo-related cleanup is outside this task's authority and requires explicit authorization from `bot:emo`; Orca content is never within mgo cleanup authority.

No emo or Orca artifacts were inspected, modified, or removed. Only the mgo working tree, the owner-provided RSI plan, and this task's known GitHub repository context were used.
