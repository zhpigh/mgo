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


## Frozen crate verification

`git diff --name-only e526ac3a227ac710c47093f28547139b37b05a07 -- crates/mgo-core crates/mgo-protocol` prints nothing, both before staging and after staging, for every commit on this branch in this lane. A per-file comparison of the HEAD blobs against the baseline git objects across both frozen crates printed exactly:

```
HASHES IDENTICAL
```

The historical file `docs/reviews/wp1-current-33-file-manifest-sha256.txt` records hashes that differ from this baseline for many files and is stale relative to it; it was not used as the comparison.

## Privacy gate

- Tracked-tree grep for `/(Users|home)/[A-Za-z0-9._-]+/` across `git ls-files`: no matches.
- `bash scripts/check_privacy.sh`: exit 0, "367 file scans clean; redaction regression present in source; no tracked .env files". All eight Phase 1 scopes were scanned.
- The redaction commits `01aa0a9`, `a907cc2` and `adf8efc` are ancestors of this branch head.

## Provenance

The `crates/mgo-daemon/src/desktop_runtime/**` subtree was cherry-picked verbatim from the upstream integration line with `git cherry-pick -x`; the nine upstream commits are `0b50fe9`, `2237323`, `6a27be7`, `9976452`, `21116b6`, `0c62ba6`, `e4f1fb8`, `58a128d`, `bf47f34`. The subtree was verified byte-identical to the corresponding upstream integration tree. No commit in that subtree was dropped or edited.

## Limitations

- No named-device testing, no simulator, no GUI, no credential, no account and no external-service side effect occurred.
- No L2+ capability is claimed. iPhone and HarmonyOS remain unverified against real devices.
- The desktop adapters depend on `mgo-daemon`, which inverts the intended layering; this is recorded as a design note only.
- `crates/mgo-backend-ios/src/lib.rs` does not declare `mod journal;`, so that file is not compiled.
- `mgo-mcp` and `mgo-harness` test counts are unknown: they have never executed, because `cargo test --workspace` aborts at the first failing target.
