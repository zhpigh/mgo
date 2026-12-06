# Integration-script count gate — 2026-12-07

- Base: `2a1c75890ac9c70df10bb267d441996e65b2c627` (origin/master at cut time)
- Check introduced: `f19824a23905424cd96a17c566e2eaaf0c96f1d1`
- Draft PR: #23, `zhpigh/fix-integration-script-count` -> `master`
- Shape: **B** — a minimal machine-readable `integration-vocabulary:` block is
  the single place the workflow states counts. Shape A (parsing the existing
  English prose) was rejected because it is coupled to another delivery's exact
  wording and cannot be checked without depending on word order.

## What is derived (no literal count in the check)

`scripts/check_integration_scripts.py` computes, at run time:

| quantity | source |
| --- | --- |
| integration array | `scripts=(...)` entries in `.github/workflows/phase1-evidence.yml` |
| behavioural scripts | array entries minus `harness.py` (import check only) |
| harness importers | files under `tests/integration/` whose text contains `from harness import` |
| separate gate contract | `source_drop_contract.py` |
| header chain | must equal the justfile `integration` recipe, same order, with the gate contract last and marked |

Structural invariants (array vs justfile, file existence, the harness
import-check branch, the separate-gate invocation) run unconditionally and
contain no hardcoded count. Stated counts are verified only when the
vocabulary block exists.

## Counts this checkout computes

| checkout | array | behavioural | harness importers |
| --- | --- | --- | --- |
| base `2a1c758` | 12 | 11 | 7 |
| PR19 tree (`origin/pr19`) | 12 | 11 | 7 |
| PR20 tree (`origin/pr20`) | 13 | 12 | 8 |

## Deliberate-mismatch proof

A temporary copy of the workflow was given the documented post-change shape
(corrected chain + vocabulary block), then one stated number was flipped. The
copy lives outside the tree; no tracked file was mutated.

- adopted copy, correct: exit **0**
  `verified integration-array=12 behavioural-scripts=11 harness-importers=7 ...`
- adopted copy, `behavioural-scripts: 10`: exit **1**
  `workflow-wrong.yml:38: 'behavioural-scripts' says 10, but the computed behavioural scripts count is 11`
- adopted copy, `integration-array: 11`: exit **1**, names `11` vs computed `12`
- adopted PR20 copy, `harness-importers: 9`: exit **1**, names `9` vs computed `8`
- real tree, block absent: exit **0** with an explicit `NOT VERIFIED` banner
  that names what was not checked and prints the computed block; structural
  invariants were verified. This is not a pass for the stated counts.

`git status --porcelain` printed nothing after the code commit; the temporary
copies are under the OS temp directory.

## Local gate results

- `python3 scripts/check_docs.py`: exit 0
- `python3 scripts/check_skill_package.py`: exit 0
- `python3 scripts/check_source_drop.py`: exit 0
- `bash scripts/check_privacy.sh`: exit 0
- `just check-fast`: not run to completion locally; `preflight` paused because
  the machine-wide heavy slot was occupied by another agent's cargo/rustc.
  Heavy work is delegated to the hosted lanes.

## Limitation / wiring

The workflow and justfile are owned by other deliveries, so this branch does
not edit them and the check is not yet registered. Until the vocabulary block
lands the check reports `NOT VERIFIED` and exits 0; it must not be registered
in the trusted lane before that block is applied. Registration lines are in the
delivery report. The check hard-fails on the first disagreement once the block
exists, so it is safe to rebase from files: every number is derived at run time.
