# Integration-script count gate — 2026-12-07

- Base: `2a1c75890ac9c70df10bb267d441996e65b2c627` (origin/master at cut time)
- Check introduced: `f19824a23905424cd96a17c566e2eaaf0c96f1d1`
- Draft PR: #23, `zhpigh/fix-integration-script-count` -> `master`
- Shape: **B** — a minimal machine-readable `integration-vocabulary:` block is
  the single place the workflow states counts. Shape A (parsing the existing
  English prose) was rejected because it is coupled to another delivery's exact
  wording and cannot be checked without depending on word order.

## What is gated today and what is only derived

This distinction is the honest state of the gate. Read it before treating the
PR as "the counts are now checked".

| property | on the current tree | after the vocabulary block lands |
| --- | --- | --- |
| workflow array == `harness.py` + justfile `integration` recipe, same order | **gated unconditionally** | gated |
| each array/justfile script exists under `tests/integration/` | **gated unconditionally** | gated |
| `harness.py` has its import-check branch; `source_drop_contract.py` is invoked separately | **gated unconditionally** | gated |
| stated `integration-array` count == computed | only derived, **NOT gated** | gated |
| stated `behavioural-scripts` count == computed | only derived, **NOT gated** | gated |
| stated `harness-importers` count == computed | only derived, **NOT gated** | gated |
| header chain == justfile order with the separate gate last and marked | only derived, **NOT gated** | gated |

On the current tree the header chain is **not** verified by this gate: it still
omits `phone_api_contract.py` and `sdk_contract.py`. It was verified only by the
coordinator's manual correction on a copy. The check enforces the chain only
once the block exists, because the chain is prose that another delivery owns.
No count is written in the check; every number and the chain are derived from
the array, the files and the justfile at run time.

## What is derived (no literal count in the check)

`scripts/check_integration_scripts.py` computes, at run time:

| quantity | source |
| --- | --- |
| integration array | `scripts=(...)` entries in `.github/workflows/phase1-evidence.yml` |
| behavioural scripts | array entries minus `harness.py` (import check only) |
| harness importers | files under `tests/integration/` whose text contains `from harness import` |
| separate gate contract | `source_drop_contract.py` |
| header chain | compared to the justfile `integration` recipe, same order, gate contract last and marked |

## Counts this checkout computes

| checkout | array | behavioural | harness importers |
| --- | --- | --- | --- |
| base `2a1c758` | 12 | 11 | 7 |
| PR19 tree (`origin/pr19`) | 12 | 11 | 7 |
| PR20 tree (`origin/pr20`, two-delivery intermediate) | 13 | 12 | 8 |
| **three-delivery merged tree (PR19 + PR20 + PR22 + the coordinator's array/justfile/chain lines)** | **14** | **13** | **9** |

Do **not** treat 13/12/8 as the final merged-tree state. Three deliveries add
integration scripts: PR20 adds `desktop_api_contract.py`, and PR22 adds
`sdk_phone_socket_contract.py` (which has `from harness import ROOT`). PR22's
branch adds the script file only; the coordinator adds its array entry,
justfile recipe line and header-chain token at rebase. On a synthetic tree
combining PR20's files with PR22's script and those three additions, the gate
prints and the tree computes 14 array entries, 13 behavioural scripts and 9
harness importers.

The rule for the block is: the numbers are whatever this gate prints for the
tree it runs on. Verify on the actual merged tree before pasting; paste the
gate's output rather than computing by hand. If the merged tree does not
compute to 14/13/9, the gate's output is the truth and the difference must be
investigated before the block lands. On that tree the block is:

```
# integration-vocabulary:
#   integration-array: 14
#   behavioural-scripts: 13
#   harness-importers: 9
#   separate-gate: source_drop_contract.py
```

The block belongs in the workflow header as its own contiguous comment block,
after the integration prose. The header chain on that same tree must already
include `phone_api_contract.py`, `desktop_api_contract.py` and
`sdk_phone_socket_contract.py` in justfile order and end with
`source_drop_contract (gate contract)`.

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
  that names what was not checked and prints the computed block; the
  unconditional structural invariants were verified. This is not a pass for the
  stated counts.

`git status --porcelain` printed nothing after the code commit; the temporary
copies are under the OS temp directory.

## Registration lines the coordinator must add

**Before the block lands: register nowhere.** The check exits 0 with
`NOT VERIFIED`; registering it would add a green step that does not gate the
stated counts (the coordinator's sequencing constraint).

**After the block lands**, add all four of the following.

1. `justfile`, `policy` recipe — after line 33 `python3 scripts/check_docs.py`:

   ```
       python3 scripts/check_integration_scripts.py
   ```

   This puts the gate in the trusted lane, because `.github/workflows/check.yml`
   runs `just check`, which runs `just policy`. This is the registration that
   actually blocks a merge.

2. `scripts/check_docs.py`, `JUSTFILE_REQUIRED` — after
   `"python3 scripts/check_docs.py",`:

   ```python
       "python3 scripts/check_integration_scripts.py",
   ```

   This makes the docs gate fail if the justfile line in (1) is removed.

3. `.github/workflows/phase1-evidence.yml`, `policy` step — after the
   `check_docs.py` block that ends at line 143:

   ```yaml
             if python3 scripts/check_integration_scripts.py; then
               echo "policy-result: PASS check_integration_scripts.py"
             else
               result=$?
               echo "policy-result: FAIL check_integration_scripts.py (exit ${result})"
               status=1
             fi
   ```

   Also change the step comment at line 129 from "these four" to "these five",
   and add the name to both summary rows at lines 170 and 172. The matching
   `JUSTFILE_REQUIRED` entry in (2) must land in the same step: the workflow
   comment and the docs-gate list must agree on how many policy checks run.

4. The evidence lane's `policy` step is a reporting complement, not the merge
   gate. Recommendation: register in **both** the trusted lane (1) and the
   evidence lane (3). The trusted lane is what blocks a merge; the evidence
   lane gives the per-check `policy-result:` line. If only one is acceptable,
   the trusted lane is the one that matters.

## Local gate results

- `python3 scripts/check_docs.py`: exit 0
- `python3 scripts/check_skill_package.py`: exit 0
- `python3 scripts/check_source_drop.py`: exit 0
- `bash scripts/check_privacy.sh`: exit 0
- `just check-fast`: not completed locally; `preflight` paused because the
  machine-wide heavy slot was occupied by another agent's cargo/rustc. Heavy
  work is delegated to the hosted lanes.

## Limitation

The workflow and justfile are owned by other deliveries, so this branch does
not edit them and the check is not registered. The check is safe to rebase
because every number is derived at run time; it hard-fails on the first
disagreement once the block exists. It makes a separate chain-equality parser
redundant once the block lands, but does not replace one before then.
