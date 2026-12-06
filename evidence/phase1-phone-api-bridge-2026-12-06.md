# Phase 1 phone API bridge lane evidence (2026-12-06)

## Scope and exact revisions

- Repository: <https://github.com/zhpigh/mgo>
- Branch (assigned, unchanged): `zhpigh/phase1-stage2-integrated`
- Worktree: the assigned Orca worktree for this branch (path omitted: the tracked tree must carry no absolute home path)
- Orca task / dispatch / session: `task_92a643089ef7` / `ctx_4bc442ae7b73` / `2bd62000-50a3-4288-91aa-c83c5601b995`
- Frozen baseline for `crates/mgo-core` and `crates/mgo-protocol`: `e526ac3a227ac710c47093f28547139b37b05a07`
- Toolchain: `dtolnay/rust-toolchain@stable` (hosted runner), `just` via `taiki-e/install-action@just`
- Compile/test channel: the hosted `exact-head-and-merge-candidate` workflow, job `head-check`, step `Run just check`. No local cargo, rustc, clippy, build or test command was run on this machine; only file-scoped `rustfmt --edition 2024` was run locally.

## Round 1: `dc2df0682a23b1d9991082909251f38fbd43f3ac`

- Hosted run: <https://github.com/zhpigh/mgo/actions/runs/47639503631> (conclusion `failure`).
- Change: `crates/mgo-daemon/src/phone_api/tests.rs` and `crates/mgo-daemon/src/phone_api/platform_tests.rs` only. The four shared action-fixture literals were corrected from `"preconditions": [{"predicate": "target_available"}]` to the frozen nested shape `"preconditions": [{"predicate": {"predicate": "target_available"}}]` (and the same for `postconditions`).
- Diagnosis: `ObservationPredicateWire` is `#[serde(tag = "predicate")]` and the pre/postcondition wrapper itself has a `predicate` field, so the correct JSON is `{"predicate":{"predicate":"target_available"}}`. The bare string failed Serde before runtime admission, and the decode failure was reported as the redacted `PhoneApiError::Malformed`, whose `.code()` is `InvalidRequest`. That masked every later-stage expectation.
- Classification: test-fixture correction. No DTO, route, wire-byte or expectation change.
- Result: `mgo-daemon` library went from 74 passed / 14 failed to 83 passed / 5 failed; `phone_api` was 15 passed / 5 failed. The remaining five were unmasked later-stage failures, not further Serde problems.

## Round 2: `bfb0b715711b1da9d0696d10c52d41fdcb087d1a`

- Hosted run: <https://github.com/zhpigh/mgo/actions/runs/47639941689> (conclusion `failure`).
- Failure class: compile error, `E0308` at `crates/mgo-daemon/src/phone_api/mod.rs:244`. The stale fence classification returned a bare `mgo_core::phase1::ProtocolError` from a function whose error type is `PhoneApiError`.
- No test was weakened, deleted or ignored; no allow attribute was added.

## Round 3: `aea9f86306cb76b284445d8349b864c1ee401901`

- Hosted run: <https://github.com/zhpigh/mgo/actions/runs/47642984181> (conclusion `failure`).
- Change: `crates/mgo-daemon/src/phone_api/mod.rs` only. The stale fence classification is now returned as `PhoneApiError::from(ProtocolError::new(ErrorCode::StaleFence))`, so the produced error code stays `StaleFence`. The classification itself is unchanged and no expectation moved.
- Classification: type conversion only. Observable error codes are unchanged relative to the intent of `bfb0b71`.

### Hosted per-crate test counts from run 47642984181

| Crate | Passed | Failed |
| --- | --- | --- |
| `mgo-backend-android` | 10 | 0 |
| `mgo-backend-harmonyos` | 3 | 0 |
| `mgo-backend-ios` | 2 | 0 |
| `mgo-backend-linux` | 6 | 0 |
| `mgo-backend-windows` | 5 | 0 |
| `mgo-backend-macos` | 6 | 0 |
| `mgo-cli` | 6 + 2 | 0 |
| `mgo-client` | 0 | 0 |
| `mgo-conformance` | 47 + 0 + 4 | 0 |
| `mgo-core` | 11 + 2 + 6 + 21 + 3 + 20 + 3 | 0 |
| `mgo-daemon` (library) | 88 | 0 |
| `mgo-daemon` (binary) | 4 | 0 |
| `mgo-desktop-host` | 1 | 2 |

`mgo-mcp` and `mgo-harness` did not execute. `cargo test --workspace` aborts at the first failing target, and `mgo-desktop-host` now fails, so the two crates that had never run still have not run.

### The five phone API failures are fixed

All twenty `phone_api` tests pass, and the `mgo-daemon` library is 88 passed / 0 failed (was 85 passed / 5 failed). The five previously failing tests are now green without any expectation change:

- `platform_tests::android_dispatcher_uses_transport_without_a_second_authority`
- `platform_tests::harmonyos_dispatcher_composes_claim_open_with_fence_binding`
- `platform_tests::iphone_dispatcher_uses_platform_port_without_ios_runtime`
- `tests::emergency_fence_advances_authority_without_granting_human_input`
- `tests::wire_cannot_substitute_authority_scope_or_daemon_clock`

### New failure class: `mgo-desktop-host`

Two failures, both in tests whose own file header states they "were never compiled or executed":

1. `tests::native_host_fails_closed_for_every_input` — `crates/mgo-desktop-host/src/tests.rs:416` — `called Result::unwrap() on an Err value: Authority(OwnershipUncertain)`.
2. `tests::one_desktop_authority_per_lineage_is_shared_by_every_platform` — `crates/mgo-desktop-host/src/tests.rs:348` — `left: LedgerUnavailable`, `right: StaleSession`.

These are the first executions of these tests anywhere in the tree. They are not in the owned `phone_api/**` surface, and the `mgo-desktop-host` and `desktop_runtime/**` sources are byte-identical between this branch and the integration head `f004f98057f8dea7dd113595d28f4b0d8a46dcd2` for `crates/mgo-desktop-host/src/lib.rs`, `src/tests.rs` and `Cargo.toml`, and for `crates/mgo-daemon/src/desktop_runtime/runtime.rs` and `model.rs`. The upstream integration branch `zhpigh/phase1-integration` carries commit `da53264f` ("fix(daemon): validate the session before the fence in fence and heartbeat"), which is not on this branch and which changes exactly the desktop fence and heartbeat precedence that these two tests exercise.

#### These two failures are pre-existing upstream, not caused by this branch

The upstream integration head `1d5762fbd9c4974f34b6c2f719bc225334ff6f0a` — which contains `da53264f`, `aea9f86` and this branch's whole phone API line — was itself tested in hosted run <https://github.com/zhpigh/mgo/actions/runs/47643343150> and failed with the **identical** two failures, at the identical file and line numbers, with the identical messages:

```
thread 'tests::native_host_fails_closed_for_every_input' panicked at crates/mgo-desktop-host/src/tests.rs:416:80:
called `Result::unwrap()` on an `Err` value: Authority(OwnershipUncertain)

thread 'tests::one_desktop_authority_per_lineage_is_shared_by_every_platform' panicked at crates/mgo-desktop-host/src/tests.rs:348:5:
  left: LedgerUnavailable
 right: StaleSession
```

In that run the `mgo-daemon` library is 90 passed / 0 failed (it carries two extra upstream regression tests), and `mgo-desktop-host` is 1 passed / 2 failed. The lane stops at the same place on both heads. This branch did not introduce the defect; the phone API fix merely let the workspace test step reach a crate whose tests had never been executed.

#### Root cause 1 — `native_host_fails_closed_for_every_input`

`DesktopAuthorityRuntime::new` loads the shared store snapshot and derives its admission status with `initial_status` (`crates/mgo-daemon/src/desktop_runtime/runtime.rs:153-155`, `:779-811`). `initial_status` reports `OwnershipUncertain` whenever the snapshot holds any claim in state `Granted`, `Reserved` or `Uncertain`, or any session in state `Open`, `Ready` or `Degraded` (`:795-807`).

The test builds one `Harness` over one shared store and then, inside `for platform in DesktopPlatform::ALL`, constructs a fresh `DesktopHost` per platform (`crates/mgo-desktop-host/src/tests.rs:109-118`, `:390-418`). `DesktopHost::new` creates a new `DesktopAuthorityRuntime` over the same store, so from the second platform onward the runtime is constructed with a snapshot that already contains a live claim and a live session from the previous platform's connect and activate. Its status is therefore `OwnershipUncertain` before the platform has done anything, and `ensure_admission` (`runtime.rs:218-226`) refuses every non-safety mutation with `ErrorCode::OwnershipUncertain` (`:223`). The connect at `tests.rs:416` is refused and the `.unwrap()` panics.

The status is computed once at construction and is never re-derived from the store as it advances, so a runtime that starts `OwnershipUncertain` can never admit work again, and a runtime that starts `Available` keeps that status even after another runtime on the same store creates a claim.

#### Root cause 2 — `one_desktop_authority_per_lineage_is_shared_by_every_platform`

This test deliberately drives two runtimes over one store, so it hits the revision check. `DesktopAuthorityRuntime::apply` caches the store revision in its own `RuntimeState` (`runtime.rs:255`) and passes it to `store.apply(expected_revision, command)`. `MockDesktopAuthorityStore::apply` rejects any command whose expected revision is not the store's current revision (`crates/mgo-daemon/src/desktop_runtime/mock_store.rs:134-139`), and `DesktopRuntimeError::error_code` maps `RevisionConflict` to `ErrorCode::LedgerUnavailable` (`crates/mgo-daemon/src/desktop_runtime/model.rs:972-974`).

The test fences the Linux platform at `tests.rs:297-308` and then, on the same store, has a Windows runtime connect and activate at `tests.rs:310-324`. The Windows runtime was constructed earlier and cached the revision from before the fence, so its first `apply` carries a stale expected revision, the store rejects it with `RevisionConflict`, and the runtime reports `LedgerUnavailable` where the test expects `StaleSession` at `tests.rs:348`.

There is no revision-refresh path: nothing in `DesktopAuthorityRuntime` re-reads the store's revision before an apply, and no upstream commit on any branch adds one.

## Round 4: `ab9a8e9990648d8fc205fb994d3e0bbd8d47edf8`

The coordinator extended this lane's scope to `crates/mgo-daemon/src/desktop_runtime/**` and `crates/mgo-desktop-host/**` for the two desktop-host defects above, and then required a rebase onto the current integration head before the final push.

- Rebased onto `origin/zhpigh/phase1-integrated-all` at `58640b3`. The rebase applied cleanly, with no conflict and no manual resolution: the integration line's changes to `crates/mgo-daemon/src/desktop_runtime/mock_store.rs` (the session-before-fence ordering in `fence` and `heartbeat`) and to `crates/mgo-daemon/src/desktop_runtime/tests.rs` (the two new session-dimension regressions and the `DesktopHeartbeatCommand` import) are all present in the rebased tree alongside this lane's changes. The old pre-rebase tip `05967c9` is preserved on the local branch `backup/pre-rebase-05967c9`.
- The push was a forced update, because the rebase rewrote the branch history. The remote tip before the push was this lane's own `8806c3f`, and the push used `--force-with-lease` pinned to that exact SHA, so the push would have been refused had any other commit landed in the meantime.
- Changed files: `crates/mgo-daemon/src/desktop_runtime/runtime.rs`, `crates/mgo-daemon/src/desktop_runtime/model.rs`, `crates/mgo-daemon/src/desktop_runtime/tests.rs`. No file under `crates/mgo-desktop-host/**` was touched, and no test was weakened, deleted, ignored or given an allow attribute.

### Hosted runs for this exact SHA

The code fix is `ab9a8e9990648d8fc205fb994d3e0bbd8d47edf8`; the branch tip is `4273327eb22c…`, which adds only the evidence document on top.

| Run | SHA | Workflow | Conclusion |
| --- | --- | --- | --- |
| 47650844846 | `ab9a8e9` | `phase1-evidence` | `failure` (only the `verdict` step) |
| 47650844913 | `ab9a8e9` | `exact-head-and-merge-candidate` | `failure` (only `Run just check`) |
| 47651180056 | `4273327` | `phase1-evidence` | `failure` (only the `verdict` step) |
| 47651180047 | `4273327` | `exact-head-and-merge-candidate` | `failure` (only `Run just check`) |
| 47651387184 | `8082dc3` | `phase1-evidence` | `failure` (only the `verdict` step) |
| 47651386402 | `8082dc3` | `exact-head-and-merge-candidate` | `failure` (only `Run just check`) |
| 47651567855 | `9ce6a50` | `phase1-evidence` | `failure` (only the `verdict` step) |
| 47651567908 | `9ce6a50` | `exact-head-and-merge-candidate` | `failure` (only `Run just check`) |

Every one of these eight runs reports `test=success` and "no failing test target was recorded in the test log", with the same 390 passed / 0 failed inventory. The `exact-head-and-merge-candidate` runs fail only at `Run just check`, and only on `tests/integration/cli_contract.py`.

The `phase1-evidence` run reports these stage outcomes:

```
fmt=success
clippy=success
test=success
ignored-tests=success
policy=success
build=success
integration=failure
```

**Every test target passes. The workspace test step is green.** The run on the branch tip `4273327` reports the identical stage outcomes and the identical inventory.

The coordinator merged this fix into the integration line as `3da5076` ("merge(desktop-runtime): scope ownership admission per lineage and refresh the revision"). The integration head's own evidence run on that SHA, <https://github.com/zhpigh/mgo/actions/runs/47651176682>, reports the same stage outcomes with `test=success` and "no failing test target was recorded in the test log", and the same 390 passed / 0 failed inventory. The `crates/` content of the merge is byte-identical to `ab9a8e9`.

### The three `mgo-desktop-host` regressions

`mgo-desktop-host` is `src/lib.rs` **3 passed / 0 failed** in this run, against **1 passed / 2 failed** on the integration head. All three regressions pass unmodified:

- `one_desktop_authority_per_lineage_is_shared_by_every_platform` — pass
- `every_platform_reports_the_same_capability_vocabulary` — pass
- `native_host_fails_closed_for_every_input` — pass

### Full per-crate inventory for the whole workspace

Every target in every crate, from the `test` stage of run 47650844846. The `just check` run 47650844913 independently reports the same **390 passed / 0 failed**.

| Crate | Targets | Passed | Failed |
| --- | --- | --- | --- |
| `mgo-backend-android` | `src/lib.rs` 10 + `tests/android_end_to_end.rs` 3 | 13 | 0 |
| `mgo-backend-harmonyos` | `src/lib.rs` 3 + `tests/harmonyos_end_to_end.rs` 4 | 7 | 0 |
| `mgo-backend-ios` | `src/lib.rs` 2 + `tests/ios_end_to_end.rs` 4 | 6 | 0 |
| `mgo-backend-linux` | `src/lib.rs` 6 | 6 | 0 |
| `mgo-backend-macos` | `src/lib.rs` 5 | 5 | 0 |
| `mgo-backend-windows` | `src/lib.rs` 6 | 6 | 0 |
| `mgo-cli` | `src/main.rs` 6 | 6 | 0 |
| `mgo-client` | `src/lib.rs` 1 | 1 | 0 |
| `mgo-conformance` | `src/lib.rs` 47 + `src/main.rs` 0 + `tests/conformance.rs` 4 | 51 | 0 |
| `mgo-core` | `src/lib.rs` 11 + `tests/phase1_audit_attribution.rs` 2 + `tests/phase1_bounds.rs` 6 + `tests/phase1_contract.rs` 21 + `tests/phase1_interface.rs` 3 + `tests/phase1_rescope.rs` 20 + `tests/phase1_target_idempotency.rs` 3 | 66 | 0 |
| `mgo-daemon` | `src/lib.rs` 92 + `src/main.rs` 4 | 96 | 0 |
| `mgo-desktop-host` | `src/lib.rs` 3 | 3 | 0 |
| `mgo-harness` | `src/lib.rs` 3 | 3 | 0 |
| `mgo-integration` | `src/lib.rs` 7 | 7 | 0 |
| `mgo-mcp` | `src/lib.rs` 7 + `src/main.rs` 0 | 7 | 0 |
| `mgo-observation` | `src/lib.rs` 0 + `tests/observation_vectors.rs` 14 | 14 | 0 |
| `mgo-peer` | `src/lib.rs` 34 | 34 | 0 |
| `mgo-phone-runtime` | `src/lib.rs` 25 | 25 | 0 |
| `mgo-protocol` | `src/lib.rs` 10 + `tests/phase1_wire.rs` 24 | 34 | 0 |
| **total** | 34 targets | **390** | **0** |

**`mgo-mcp` is 7 passed / 0 failed and `mgo-harness` is 3 passed / 0 failed.** Both had never executed in any prior run on this branch, because `cargo test --workspace` used to abort at the first failing target. The integration line's `--no-fail-fast` test recipe is what allowed the remaining crates to run, and now that every target is green the whole workspace inventory is available.

The `mgo-daemon` library is 92 passed / 0 failed, up from 88 on the previous round: the two new regressions plus the two the integration line added.

### The remaining failure is pre-existing and outside this lane

Both runs fail on the same thing, and it is not the desktop runtime. The `integration` stage reports:

```
integration-result: FAIL cli_contract.py (exit 1)
```

with

```
subprocess.TimeoutExpired: Command '[.../target/debug/mgo-cli', '--addr', '127.0.0.1:...', 'tap', '1', '1', '...', '201', '202', '1000']' timed out after 7 seconds
```

`tests/integration/cli_contract.py:222` runs a queued CLI tap and waits for it to complete within seven seconds. The CLI does not return in time. The other eight contract scripts pass, including `mock_contract.py`, which reports "8 deterministic fixtures, no HTTP surface and loopback-only daemon transport, 20 phone API bridge tests, 19 shared desktop authority runtime tests passed".

This failure is **not** introduced by this branch. It reproduces identically on the integration head:

| Run | Head SHA | `test` | `cli_contract.py` |
| --- | --- | --- | --- |
| 47649645625 | `58640b3` (integration head) | failure (2 desktop-host tests) | FAIL |
| 47650366804 | `6d12f5f` | failure (2 desktop-host tests) | FAIL |
| 47650513585 | `0bb376d` | failure (2 desktop-host tests) | FAIL |
| 47650518963 | `0bb376d` | failure (2 desktop-host tests) | FAIL |
| 47650844846 | `ab9a8e9` (this branch) | **success** | FAIL |
| 47651171409 | `3da5076` (integration head, fix merged) | **success** | FAIL |
| 47651176682 | `3da5076` (integration head, fix merged) | **success** | FAIL |

`cli_contract.py` fails on every SHA that has run it, with the identical timeout and the identical command line. The file is byte-identical between this branch and the integration head and has not been touched since `21b3006` ("fix: correlate actions and harden local protocol boundaries"). It is a pre-existing defect in the CLI queue path, outside `crates/mgo-daemon/src/desktop_runtime/**` and outside `crates/mgo-desktop-host/**`, and outside this lane's scope. It is reported here rather than fixed, per the instruction to report the first error outside the two defects. It needs an owner.

The `mock_contract.py` and `mcp_contract.py` integration scripts failed on the older integration SHAs `58640b3` and `6d12f5f`, and pass on this branch.

### Defect 1 — ownership admission is now decided per target lineage

`ensure_admission` became `ensure_global_admission` plus `ensure_lineage_admission`.

The global half is unchanged in substance: `ControlDisabled` refuses with `AuditUnavailable`, `BackendUncertain` with `OutcomeUnknown`, and `HandoffPending` with `TransferIncomplete`, for every non-safety command over the whole runtime. The retained in-progress and `OutcomeUnknown` idempotency records and the prepared activation receipts stay global, because they are genuinely global.

The ownership half is now per lineage. `DesktopAuthorityStatus::OwnershipUncertain` is no longer treated as a global refusal by `ensure_global_admission`; it is decided by `ensure_lineage_admission` for the lineage the command addresses. For a command that addresses lineage `L`:

| State of the claim for `L` | Decision |
| --- | --- |
| no claim | admit |
| `Revoked` or `Expired` | admit |
| `Reserved` or `Granted`, this runtime granted it | admit |
| `Reserved` or `Granted`, this runtime did not grant it | refuse `OwnershipUncertain` |
| `Uncertain` | refuse `OwnershipUncertain` |

The grant record is runtime-local and deliberately non-durable. The runtime records the lineage when its own `Connect` for that lineage succeeds, and drops it when this runtime fences, releases, takes over or recovers that lineage. A restarted runtime therefore holds no grant record and refuses every lineage that still carries a live claim, until recovery fences the prior owner. That is the fail-closed restore property, and it is unchanged.

`status()` itself is unchanged and stays a global restore-safety indicator. The daemon regression at `crates/mgo-daemon/src/desktop_runtime/tests.rs` that asserts `restored.status() == OwnershipUncertain` still holds: a restored runtime has no grant record and its status still reports the store's live claim.

### The refusal does not pre-empt the store's precise codes

The store validates the session identity, the claim and the fence epoch against the exact command, and it reports the specific stale dimension. The lineage check answers only the one question the store cannot: whether the live claim for this lineage belongs to this runtime.

A naive per-lineage refusal would have replaced the store's precise code with the coarse `OwnershipUncertain` and would have broken `crates/mgo-desktop-host/src/tests.rs:348`, which expects `StaleSession` for a fenced platform's stale dispatch. The runtime therefore keeps two runtime-local sets:

- `granted_lineages` — the lineages whose live claim this runtime currently holds.
- `held_lineages` — the lineages this runtime has held at some point.

A runtime that never held the lineage is a stranger to it and is refused with `OwnershipUncertain`, which is what `crates/mgo-desktop-host/src/tests.rs:258` expects for a second platform taking a lineage that is already owned. A runtime that held the lineage and then lost it is admitted to the store, and the store reports its own precise session, claim or fence error. The distinction is a reporting distinction, not an admission difference: both are refusals of the same work.

### Defect 2 — the store revision is refreshed immediately before each apply

`DesktopAuthorityRuntime::apply` no longer reads a revision cached at construction. The new `apply_with_refresh` reads the current revision from the store with `load_validated_snapshot(self.store.as_ref())` immediately before every attempt and passes that as `expected_revision`. On `DesktopStoreError::RevisionConflict` it re-reads and retries, bounded at three attempts. Only after the bounded retries are exhausted does the error surface, as `ErrorCode::LedgerUnavailable` through the existing mapping.

The compare-and-apply boundary is kept, not removed. A writer that commits between the refresh and the apply is still detected, because the apply still carries a revision token that the store compares. The refresh only removes the false positive where the cached token was stale by construction.

### Regressions added

Two regressions in `crates/mgo-daemon/src/desktop_runtime/tests.rs`:

- `a_runtime_refuses_a_foreign_live_claim_but_admits_an_unclaimed_lineage` — one runtime owns a lineage; a second runtime over the same store is refused with `OwnershipUncertain` on that lineage, is admitted on an unrelated unclaimed lineage, and the refusal did not take the lineage away from the owner, which still activates its own reserved claim.
- `two_runtimes_over_one_store_sequence_without_a_spurious_ledger_failure` — the second runtime is constructed before the first commits, so its cached revision is stale by construction; it still connects, and the first runtime still activates afterwards.

Both regressions pass in run 47650844846, and the `mgo-daemon` library is 92 passed / 0 failed.

## Frozen crate verification

`git diff --name-only e526ac3a227ac710c47093f28547139b37b05a07 -- crates/mgo-core crates/mgo-protocol` prints nothing, both before staging and after staging, for every commit on this branch in this lane, and again after the rebase onto the integration head. A per-file comparison of the HEAD blobs against the baseline git objects across both frozen crates printed exactly:

```
HASHES IDENTICAL
```

The historical file `docs/reviews/wp1-current-33-file-manifest-sha256.txt` records hashes that differ from this baseline for many files and is stale relative to it; it was not used as the comparison.

## Privacy gate

- Tracked-tree grep for `/(Users|home)/[A-Za-z0-9._-]+/` across `git ls-files`: no matches.
- `bash scripts/check_privacy.sh`: exit 0, "442 file scans clean; redaction regression present in source; no tracked .env files". All eight Phase 1 scopes were scanned. The scan scope grew from 367 to 442 files because the branch now carries the integration line's added crates and evidence.
- `python3 scripts/check_docs.py`: exit 0.
- The redaction commits `01aa0a9`, `a907cc2` and `adf8efc` are ancestors of this branch head.

## Provenance

The `crates/mgo-daemon/src/desktop_runtime/**` subtree was cherry-picked verbatim from the upstream integration line with `git cherry-pick -x`; the nine upstream commits are `0b50fe9`, `2237323`, `6a27be7`, `9976452`, `21116b6`, `0c62ba6`, `e4f1fb8`, `58a128d`, `bf47f34`. The subtree was verified byte-identical to the corresponding upstream integration tree. No commit in that subtree was dropped or edited.

Round 4 adds `da53264f`'s session-before-fence ordering to `mock_store.rs` through the rebase onto the integration head, and adds the lineage-scoped admission and the revision refresh to `runtime.rs` and `model.rs`. The `crates/mgo-desktop-host/**` subtree was not touched by this lane in any round.

## Limitations

- No named-device testing, no simulator, no GUI, no credential, no account and no external-service side effect occurred.
- No L2+ capability is claimed. iPhone and HarmonyOS remain unverified against real devices.
- The desktop adapters depend on `mgo-daemon`, which inverts the intended layering; this is recorded as a design note only.
- `crates/mgo-backend-ios/src/lib.rs` does not declare `mod journal;`, so that file is not compiled.
- `tests/integration/cli_contract.py` still fails, on this branch and on every integration-head SHA, with a seven-second CLI tap timeout. It is pre-existing and outside this lane's scope. It is the only remaining failure in the workspace.

