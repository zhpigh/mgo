# Backend counter-semantics fix — evidence (2026-12-07)

## Item 168: local candidate on merged master

Base: `3e3a0fdf977b6bf40078651ee3916262d0c99aa1` (PR #28, after #25–#27),
plus the item-174 fixture fix `ed8eaf003fc5077b88e4125fedceb4c8ab08963a`.
Counter code: `7b65b006380700b9658aabcc2f4469a2bc2057d7`. The previous local
prep `a6650df09f2efa3a32456ccbad7f3bde83394fee`, the interrupted candidate
`65f7041b9c185914b8d2039d32299dbd1ca639eb` and published PR #24 head
`49158b33ff9bc1fb5fcaf90bb7dceff92644d971` are preserved separately.

### Completed local full gate (2026-12-07, 09:34 CST)

The full gate **completed with exit 0** on candidate
`883a95968a21b897ccc62dcbe3c32a9e8d389e5d`, run under the exclusive machine
heavy-build window granted by the local assistant. Host: macOS Darwin 24.6.0,
arm64, `rustc 1.98.0 (88d9e12ae 2026-08-18)`, `cargo 1.98.0`,
`just 1.59.0`. Caps: `CARGO_BUILD_JOBS=2`, `RUST_TEST_THREADS=2`,
`CARGO_NET_OFFLINE=true`, stages serial. Total elapsed 114 s; no slot wait
before starting.

This is the head that carries the review fixes below. An earlier complete gate
ran on `bc64872c36835ef1e96d335655379f02679a67de` (140 s, exit 0, default
suite 680 passed / 0 failed / 2 ignored); that revision was reviewed
NEEDS CHANGES, so its gate result is superseded and is **not** evidence for
this head.

**Which SHA the gate covers.** The gate above ran on `883a959`. The published
head of PR #24 is `565d4e02e8e1026e11d144055743ec3fa373af0f`, whose only
difference from `883a959` is this evidence file:
`git diff --name-only 883a959 565d4e0` prints exactly
`evidence/counter-semantics-2026-12-07.md`, and excluding that file the diff
is empty. The code tree is byte-identical, so this gate result is evidence for
the published head as well. The number is stated here because the two SHAs
differ and a reader must not mistake that difference for an unverified head.

Stages, each recorded separately and never summed:

| Stage | Exit | Elapsed |
|---|---|---|
| preflight (disk + resources) | 0 | 0 s |
| policy (docs, integration-script count, skill package, source drop, privacy) | 0 | 11 s |
| lint (`cargo fmt --all -- --check`, `cargo clippy --workspace --all-targets -D warnings`) | 0 | 8 s |
| cross-target | 0 | 17 s |
| test (default suite) | 0 | 33 s |
| test (separate `--ignored` suite) | 0 | 3 s |
| build-daemon | 0 | 1 s |
| integration (14 scripts) | 0 | 41 s |

Suite numbers, reported separately:

- Default suite `cargo test --workspace --no-fail-fast -- --test-threads=2`:
  **681 passed, 0 failed, 2 ignored** across 58 `test result:` rows;
  **0** `test result: FAILED` lines.
- Separate `cargo test --workspace -- --ignored --test-threads=2`:
  **2 passed, 0 failed, 0 ignored** across 58 `test result:` rows;
  **0** `test result: FAILED` lines.
- Cross-target: all four targets **PASS**, none skipped —
  `x86_64-pc-windows-msvc`, `x86_64-apple-darwin`, `aarch64-apple-ios`,
  `aarch64-linux-android`.
- Policy stage printed `integration-array=15 behavioural-scripts=14
  harness-importers=10 separate-gate=source_drop_contract.py`; the integration
  stage ran all 14 behavioural scripts (daemon_smoke, stdio_contract,
  mock_contract, phone_api_contract, desktop_api_contract, cli_contract,
  mcp_contract, failure_injection, disk_preflight_test,
  resource_preflight_test, skill_package_contract, sdk_contract,
  sdk_phone_socket_contract, sdk_desktop_socket_contract).

PR #24's own regressions are present and passing on this tree, by name:
`adb::tests::adb_backend_fails_closed_without_a_connected_device`,
`adb::tests::adb_backend_read_only_discovery_is_not_an_executed_action`,
`adb::tests::adb_backend_counts_a_successful_input_as_exactly_one_executed_action`,
`adb::tests::executed_action_counter_has_the_same_meaning_for_mock_and_adb`,
`tests::failed_mock_attempt_is_not_an_executed_action`,
and the review-fix regression
`adb::tests::adb_backend_reports_input_attempt_while_transport_is_in_flight`.

The previously failing item-174 fixture test also passes on this tree:
`android_accessibility::tests::cancel_and_release_succeed_only_when_the_service_confirms`.

The earlier interrupted run on `b86b1d2` (SIGTERM; exit 143) and the run on
`65f7041` that stopped at the same default-suite stage **do not count as
passes**; they are superseded by this completed run, and their incomplete
results are not added to it.

### Review fixes (commit 883a959)

An independent review of the earlier head `c2e45e0` returned NEEDS CHANGES on
five findings, all of which this commit fixes:

1. `action_attempts` was counted *after* the transport returned, so an action
   in flight reported zero attempts. `counted()` now takes a closure and a new
   `execute_input()` increments `action_attempts` before dispatching, while
   `executed_actions`, `input_reached_device` and `last_action` still change
   only after the transport returns `Ok`. The seven non-action call sites
   (discover, connect, pair, capture frame, snapshot UI tree, reconnect,
   shutdown) still touch only `real_transport_calls`.
2. `AdbProbeBackend` reported hard-coded zero attempts, so a refused execute
   claimed the backend was never asked. It now carries an attempt counter and
   reports one attempt and zero executed actions for a refused execute.
3. The `CountingBackend` and `BlockingBackend` test doubles in `mgo-core` and
   `mgo-protocol` filled both counters from one `calls` counter and reported
   `last_action: None` unconditionally. They now count attempts at dispatch
   and set executed actions and `last_action` only on success.
4. Three rejection-path guards asserted only that no action was *executed* and
   so no longer caught an attempt on a rejected request. They now also assert
   that no attempt was made (`tests/integration/cli_contract.py`,
   `tests/integration/daemon_smoke.py`, `crates/mgo-protocol/src/lib.rs`).

One assertion's message text changed without its number changing: the queued
case in `cli_contract.py` now reads "the expired queued action reached the
backend" instead of "never reached the backend". Under dispatch-time attempt
accounting that action did reach the backend and simply had not completed;
the asserted value `action_attempts == 1` is unchanged, as are the concurrent
case's 2 attempts / 1 execution.

### Rebase fidelity

None of PR #24's nine functional/test files changed upstream from `cc34dc5`
through `3e3a0fd`. The counter patch on this candidate is byte-identical to
the patch already reviewed and approved on the published head `49158b3`: for
those nine paths, `git diff cc34dc5 49158b3` and
`git diff ed8eaf0 bc64872` each produce a **33,930-byte** patch with SHA-256
`c254a3a256914e1a88fde9a05fb35013121d6d77bf07363efcb31248f5b6f89f`.
The review fixes of commit `883a959` are a separate change on top of that
patch; they touch the same four crates plus the two integration scripts and
were reviewed as their own diff.

The only other changes from the base are this evidence record, the dated
[freeze scope clarification](../docs/reviews/wp1-contract-freeze-2026-12-06.md)
and the item-174 fixture fix, which touches one file in one crate's test
module and no production code. No snapshot, manifest or gate implementation was
changed.

### Hosted evidence and review status on this head

The independent review of `c2e45e0` returned NEEDS CHANGES on five findings;
those fixes are commit `883a959` and this record. A verdict anchored to a
different SHA does not cover this head. Hosted lanes and the review verdict for
this head are recorded in the PR when it is published.

The expanded integration gate includes the desktop API, phone SDK and desktop
SDK socket contracts: 15 workflow entries, 14 behavioural scripts, 10 harness
importers, plus the separate source-drop contract. PR #24 changes assertions
in three registered scripts, not their imports or registration. The phone SDK
checks `was_dispatched` and distinguishes local refusal from a daemon response.
The desktop API and SDK check successful claim renewal and a subsequent submit;
PR #28 rejects a connect TTL equal to heartbeat interval plus safety margin.
These assertions concern authority, dispatch and transport, not `BackendStatus`
or device delivery. They complement the refusal, discovery, successful-input,
mock parity and timeout counter regressions listed below.

## Historical PR #24 revisions and evidence

| Item | Value |
|---|---|
| Repository | <https://github.com/zhpigh/mgo> |
| Branch | `zhpigh/mgo-counter-semantics` |
| Base | `cc34dc532af8ef5da2bab0c9ad538c2fa7e2f86a` (`origin/master`, PR #19) |
| Code revision under test | `51d2bbd74f61dce6afbbc91dd7ca5240aa69b2ca` |
| Toolchain | `rustc 1.98.0 (88d9e12ae 2026-08-18)`, `cargo 1.98.0 (797e8a9bc 2026-08-05)`, `just 1.59.0`, `Python 3.11.9` |
| Host | macOS Darwin 24.6.0, arm64 |

This evidence file is the only change in the trailing docs-only commit on the
branch. The code under test is exactly
`51d2bbd74f61dce6afbbc91dd7ca5240aa69b2ca`; the local run below included the
rebased evidence file with documentation edits in progress.

`origin/master` advanced twice after this branch was first cut: once to
`2a1c758` (PR #18, the phone API listener), then to
`cc34dc532af8ef5da2bab0c9ad538c2fa7e2f86a` (PR #19, phone documentation).
Both rebases were mechanical. Neither PR touched any of the ten files this
change modifies. Immediately after the second rebase and before the wording
correction below, the branch diff restricted to those ten files was
byte-identical to the pre-rebase diff: `git diff 2a1c758 585f298` and
`git diff cc34dc5 9d8ce8e` each produced a 49,030-byte patch with SHA-256
`a45d95004f4fd0d6ce8c9d5216a5c6d6ac8200f3f3aa8dd6162741fb43ef6432`.
No pre-rebase CI result is counted for the new head.

**This is compile and deterministic-test evidence, not device evidence.** No
real device, credential, account, message body or frame content was used. No
input reached any device as part of this work.

## What was wrong

Measured on the pre-fix code. PR #18 did not touch these files, so the same
defect is present at `2a1c758`:

- `crates/mgo-backend-android/src/adb.rs` assigned `action_calls` and
  `real_transport_calls` from the same counter and incremented it in
  `counted()` on every transport call. `discover`, `connect`, `pair`,
  `reconnect`, `capture_frame`, `snapshot_ui_tree`, `execute_device_input` and
  `shutdown` were indistinguishable. One read-only enumeration produced
  `action_calls: 1`.
- `execute()` wrote `last_action` *before* the transport call, so a refused
  execute with no connected device left `last_action = "tap"`.
- The compiled mock backend counted every `execute()` call (including refused
  and timed-out attempts) as `action_calls`, so the same field name meant
  different things on the mock and ADB backends.
- `crates/mgo-backend-android/src/mock.rs` is never compiled (`mod mock;` is
  not declared) and assigned `action_calls` from a device-boundary counter
  that includes clipboard/power/window calls.

## New field semantics

`BackendStatus` now separates attempts, executions, transport traffic and real
device delivery. The two new fields are additive; every existing field name is
preserved.

| Field | Meaning |
|---|---|
| `action_calls` | Input actions the backend **executed successfully** (the device-boundary call returned `Ok`). Same meaning on every backend. Never counts discovery, connection, pairing, reconnect, frame capture, UI-tree snapshots, shutdown, or a refused/timed-out attempt. |
| `action_attempts` | Every input action the backend was asked to execute, including refusals and timeouts. Proves an attempt happened, never a success. |
| `real_transport_calls` | Calls that crossed the real transport boundary, whatever their purpose or outcome. Unchanged from base. |
| `last_action` | The most recent **successfully executed** action kind, or `None`. A refused or timed-out attempt does not set it. |
| `input_reached_device` | `true` only once an input executed successfully against a real device. Always `false` for a mock. A reader can therefore tell from the payload alone whether input reached a device without knowing which backend is selected. |

The `input_reached_device` doc comment states the limit of the success it
records: an ADB `execute_device_input` returning `Ok` means the transport
accepted the command and the device's shell reported success; it does not by
itself prove that the UI changed or that the intended effect occurred. A device
report must not cite the flag as proof that an action took effect.

The struct and every field carry doc comments in
`crates/mgo-core/src/lib.rs` (requirement g).

## Consumer handling

Every consumer was found by grepping the whole tree (including `.py`, `.html`,
`.md`, `.json`) for `action_calls`, `action_attempts`, `real_transport_calls`,
`last_action` and `input_reached_device`.

| Consumer | Change |
|---|---|
| `crates/mgo-core/src/lib.rs` `BackendStatus` | Added the two fields, the struct doc comment, per-field doc comments, and the transport-success limit on `input_reached_device`. Updated the two in-crate test backends (`CountingBackend`, `BlockingBackend`) to populate the new fields. |
| `crates/mgo-backend-android/src/adb.rs` | Separate `executed_actions`, `action_attempts`, `real_transport_calls` and `input_reached_device` counters. `last_action` is set only on `Ok`. `power`/`window` inputs are recorded as input attempts/executions too. |
| `crates/mgo-backend-android/src/lib.rs` | `MockAndroidBackend` now counts only successful executions in `action_calls`, every call in `action_attempts`, and sets `last_action` only on `Ok`; `input_reached_device` is always `false`. `AdbProbeBackend` reports the new fields as zero/false. |
| `crates/mgo-backend-android/src/mock.rs` | **Clearly marked**, not deleted: top-of-file notice says it is never compiled and its stale `BackendStatus` literal must not be used as authority. |
| `crates/mgo-protocol/src/lib.rs` | `ListDevices` (`:143`) and `GetBackend` (`:284`) serialize `BackendStatus` unchanged; the additive fields flow through automatically. Updated the `BlockingBackend` test literal. The assertions at `:529` and `:733` still assert executed actions and pass unchanged. |
| `apps/mgo-desktop/index.html` | Added “Actions executed”, “Action attempts” and “Input reached device” readouts; relabelled the last-action line “last executed”. |
| `tests/integration/daemon_smoke.py` | Added assertions that one mock execute yields `action_calls == 1`, `action_attempts == 1`, `input_reached_device is False`. Existing unchanged-after-rejection assertions kept. |
| `tests/integration/mock_contract.py` | Added the same mock assertions after a successful execute. |
| `tests/integration/cli_contract.py` | Split the helper into executed (`action_calls`) and attempts (`action_attempts`); the in-flight waits now read attempts. The concurrent-deadline test asserts `action_attempts == 2` and `action_calls == 1`, which is stricter than the old single `== 2` assertion. |
| Daemon HTTP/CLI/MCP status | `ControllerStatus` embeds `BackendStatus`, so `/api/status`, `get_status`, `list_devices` and `get_backend` carry the new fields with no code change. Covered by the integration contracts. |
| `crates/mgo-conformance/...` vectors and `crates/mgo-backend-ios/src/mock.rs` | Only use `real_transport_calls` (unchanged) or an unrelated local `last_action` field. Unaffected. |

No dependency was added to the root `Cargo.toml`.

## Required regressions (requirement d)

All are deterministic, synthetic-fixture tests. The “old-behaviour” column is
the observed panic when the base semantics were temporarily reintroduced on the
fixed tree; the fix was restored with `git checkout` afterwards. The test code
is unchanged by the rebase and by the comment clarification.

| # | Test (file:line) | Assertion that catches the defect | Observed failure under old semantics |
|---|---|---|---|
| 1 | `crates/mgo-backend-android/src/adb.rs:382` `adb_backend_fails_closed_without_a_connected_device` | `adb.rs:409-410`: refused execute ⇒ `action_calls == 0` (also `last_action == None`, `action_attempts == 1`, `real_transport_calls == 1` preserved) | `assertion left == right failed: a refused execute must not be reported as an executed action; left: 1, right: 0` |
| 2 | `crates/mgo-backend-android/src/adb.rs:532` `adb_backend_read_only_discovery_is_not_an_executed_action` | `adb.rs:540-541`: read-only discover ⇒ `action_calls == 0` (also `action_attempts == 0`, `last_action == None`) | `assertion left == right failed: discover must not be reported as an executed action; left: 1, right: 0` |
| 3 | `crates/mgo-backend-android/src/adb.rs:552` `adb_backend_counts_a_successful_input_as_exactly_one_executed_action` | `adb.rs:567-568` connect ⇒ `action_calls == 0`; `adb.rs:579-580` one successful input ⇒ `action_calls == 1`, `action_attempts == 1`, `last_action == Some("tap")`, `input_reached_device == true` | `assertion left == right failed: connect is a transport call, not an executed action; left: 1, right: 0` |
| 4 | `crates/mgo-backend-android/src/adb.rs:597` `executed_action_counter_has_the_same_meaning_for_mock_and_adb` | `adb.rs:620-625`: after one successful input both backends report `action_calls == 1`, `action_attempts == 1`, the same `last_action`; ADB `input_reached_device == true`, mock `false`; a failed mock attempt keeps `action_calls == 0` | `assertion left == right failed; left: 2, right: 1` |
| extra | `crates/mgo-backend-android/src/lib.rs:324` `failed_mock_attempt_is_not_an_executed_action` | `lib.rs:331-333`: timed-out mock attempt ⇒ `action_calls == 0`, `action_attempts == 1`, `last_action == None` | `assertion left == right failed: a timed-out attempt must not be reported as executed; left: 1, right: 0` |

Under the reintroduced old semantics the same run reported 7 failing tests in
total; with the fix, all 22 `mgo-backend-android` unit tests pass.

## Historical local full gate (requirement 2)

Command, with HEAD at `9d8ce8e5ba720f5a4e1ddc887895b931e2d532b8` (only the evidence file modified):

```sh
MGO_TASK_BUDGET_MIB=2048 just check
```

- Exit code: **0**
- `test result: FAILED` lines: **0**
- Default `cargo test --workspace --no-fail-fast -- --test-threads=2`:
  **670 passed, 0 failed, 2 ignored** (58 `test result:` lines)
- Separate `cargo test --workspace -- --ignored --test-threads=2`:
  **2 passed, 0 failed, 0 ignored** (58 `test result:` lines)
- Cross-target stage: all four targets **PASS** (`x86_64-pc-windows-msvc`,
  `x86_64-apple-darwin`, `aarch64-apple-ios`, `aarch64-linux-android`)
- Policy, build and the eleven scripts in `just integration` passed,
  including `phone_api_contract.py`; final line:
  `quality gate: all Phase 1 stages passed`.
- Resource preflight initially paused for another build. The successful run
  passed preflight with `CARGO_BUILD_JOBS=2` / `RUST_TEST_THREADS=2`.

## Historical hosted lanes (requirement 3)

[Draft PR #24](https://github.com/zhpigh/mgo/pull/24) records the exact pushed head,
local rerun, and hosted results. Push runs test the head. On `pull_request`,
`head-check` tests the head; `phase1-evidence` and `merge-candidate` test the
synthetic merge commit. Pre-rebase run IDs do not verify this revision.

## Frozen Phase 1 contract path check (requirement 6)

```sh
git diff --name-only 3e3a0fdf977b6bf40078651ee3916262d0c99aa1 HEAD -- \
  crates/mgo-core/src/phase1 crates/mgo-protocol/src/phase1 \
  crates/mgo-protocol/test-vectors crates/mgo-core/tests \
  crates/mgo-protocol/tests crates/mgo-core/src/peer_ports.rs
```

Output: **empty**. This is the frozen Phase 1 *contract path* diff only. It
does not cover the frozen WP1 *file* entries, two of which did drift (below).

## Historical WP1 file hashes (comparison only, not a gate)

The freeze manifest (`docs/reviews/wp1-final-file-set-sha256.txt`, in
`~/orca/workspaces/mgo/wp1-phase1-domain-wire-impl`) lists two files this
change touches. Both had already drifted on `master` before this task, and this
correctness change adds further drift. Stated plainly:

| File | Historical manifest | Base `3e3a0fd` (same bytes as `cc34dc5`) | Local counter code `7b65b00` (same bytes as published `49158b3`) |
|---|---|---|---|
| `crates/mgo-core/src/lib.rs` | `f07da4ae6fe6b433fd81ef768c23cb711750ab98cda582335137ee1c67867b89` | `ec098ae03815bc2bf0e8e9f1e68b4b393280d693918898ca934b963daa81ee4b` | `3be281556816c331eb2b5ccab46cf4dd1690775ffdffa9d9309b822febd4eaaa` |
| `crates/mgo-protocol/src/lib.rs` | `436ac4418ba06019cd563a11c6cec0afda04cac2823db3e9777c665278b7f742` | `b1c83a5058aadc480aa0379848248a2f4e3c188f943a6da65bf043d57c57c8fe` | `92e7079e9e4c76ac650a96a4bba93da48acf46587c44f75ad67646554a794412` |

So the frozen Phase 1 *contract path* diff is empty, while the frozen *file*
hashes for these two entries differ further from the manifest. The core file
changes `BackendStatus` and its in-crate test fixtures; the protocol file
extends the `BlockingBackend` test fixture. The freeze manifest is unchanged.
Item 169 / e3219 resolved the policy: these hashes describe historical drift;
manifest matching is not a pass criterion for merged master.

## Facts, targets and hypotheses

**Facts (measured):**

- The pre-fix code counted transport calls as actions and set `last_action`
  before the transport call; PR #18 did not touch those files.
- The full local gate on candidate `883a959` completed with exit 0: 681 passed /
  0 failed / 2 ignored on the default suite (58 result rows) and 2 passed /
  0 failed / 0 ignored on the separate `--ignored` suite (58 result rows);
  0 `test result: FAILED` lines in either; all four cross-targets PASS; all
  14 integration scripts and the policy stage passed.
- The four required regressions fail when the old semantics are reintroduced
  and pass on the fixed tree.

**Targets (the intended meaning now encoded):**

- `action_calls` is executed input actions in every backend.
- `action_attempts` is every execute attempt.
- `last_action` is the last successful action.
- `input_reached_device` distinguishes real-device delivery from mock
  execution, and records transport success only, not a UI effect.

**Hypotheses:** none are claimed as fact. In particular, an ADB transport `Ok`
is evidence that the input command was accepted by the connected device's adb
shell, not that a UI effect was observed. No such observation was made.

## Limitations

- No real device was connected or driven. No capability status changed and no
  `verified_on_named_host` row was added. A counter fix proves nothing about a
  device.
- The `adb_backend_counts_a_successful_input_as_exactly_one_executed_action`
  test uses a deterministic fake `adb` executable and a synthetic serial; it
  proves the counter wiring, not device behaviour.
- Hosted CI is compile/lint/deterministic-test evidence only.
- `crates/mgo-backend-android/src/mock.rs` remains never-compiled reference
  material; it was marked, not deleted.
