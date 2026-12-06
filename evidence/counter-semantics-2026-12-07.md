# Backend counter-semantics fix — evidence (2026-12-07)

## Item 168: local preparation on PR #25 (not gate or review evidence)

Local prep base: `38a2dfa5ad5d3a2b543d83be1c586caca294045d`; rebased code commit:
`47cda6b4282ecfe3e31212356daa4e15ff98b61e`. The published PR #24 head remains
`49158b33ff9bc1fb5fcaf90bb7dceff92644d971` on `cc34dc5`. **All test counts,
CI runs and review references below are historical.** No device, Cargo test,
full gate or hosted lane was run for this local candidate; it has no review verdict.

`git diff --name-status` gives the same ten status/path entries on each base.
Before this note, the two `git diff --full-index --binary` patches were identical
on all ten paths (49,445 bytes). Excluding this evidence file, they remain
byte-identical (34,524 bytes; SHA-256 `de159a74504dbe6a284de660cb1b3b5342326b665ed87036d40eb413262e798f`).
The six contract path groups listed below still have an empty diff. For both
frozen files, the `cc34dc5` base hashes below also hold at `38a2dfa`, and the
historical code hashes also hold at the prep head. No freeze policy or manifest
was changed; accepting the drift is still an owner decision.

PR #25 expands the gate, not the meaning of backend counters. The desktop
contract asserts a dispatched operation, its claim/fence scope, audit and
refusals. The phone SDK contract uses `AndroidInputAdapter` over
`MockAndroidTransport` and checks completion/operation ID, `was_dispatched`,
local `not_sent` versus daemon `response_received`, and fence journaling.
Neither reads `BackendStatus` or treats dispatch as proof of device delivery.
These contracts complement, rather than replace, the counter regressions below.
The count policy checks registration, order and `from harness import` lines:
13 behavioural scripts, a 14-entry workflow array including the harness import
check, nine harness importers, and a separate source-drop contract. PR #24
changes assertions in three registered scripts, not their registration or imports.
This is source inspection, not a pass on the expanded gate.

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

## Local full gate (requirement 2)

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

## Hosted lanes (requirement 3)

[Draft PR #24](https://github.com/zhpigh/mgo/pull/24) records the exact pushed head,
local rerun, and hosted results. Push runs test the head. On `pull_request`,
`head-check` tests the head; `phase1-evidence` and `merge-candidate` test the
synthetic merge commit. Pre-rebase run IDs do not verify this revision.

## Frozen Phase 1 contract path check (requirement 6)

```sh
git diff --name-only origin/master HEAD -- \
  crates/mgo-core/src/phase1 crates/mgo-protocol/src/phase1 \
  crates/mgo-protocol/test-vectors crates/mgo-core/tests \
  crates/mgo-protocol/tests crates/mgo-core/src/peer_ports.rs
```

Output: **empty**. This is the frozen Phase 1 *contract path* diff only. It
does not cover the frozen WP1 *file* entries, two of which did drift (below).

## Frozen WP1 manifest drift (disclosed)

The freeze manifest (`docs/reviews/wp1-final-file-set-sha256.txt`, in
`~/orca/workspaces/mgo/wp1-phase1-domain-wire-impl`) lists two files this
change touches. Both had already drifted on `master` before this task, and this
correctness change adds further drift. Stated plainly:

| File | Frozen manifest | Base `cc34dc5` (already different) | Code revision `51d2bbd` |
|---|---|---|---|
| `crates/mgo-core/src/lib.rs` | `f07da4ae6fe6b433fd81ef768c23cb711750ab98cda582335137ee1c67867b89` | `ec098ae03815bc2bf0e8e9f1e68b4b393280d693918898ca934b963daa81ee4b` | `3be281556816c331eb2b5ccab46cf4dd1690775ffdffa9d9309b822febd4eaaa` |
| `crates/mgo-protocol/src/lib.rs` | `436ac4418ba06019cd563a11c6cec0afda04cac2823db3e9777c665278b7f742` | `b1c83a5058aadc480aa0379848248a2f4e3c188f943a6da65bf043d57c57c8fe` | `92e7079e9e4c76ac650a96a4bba93da48acf46587c44f75ad67646554a794412` |

So the frozen Phase 1 *contract path* diff is empty, while the frozen *file*
hashes for these two entries differ further from the manifest. The core file
changes `BackendStatus` and its in-crate test fixtures; the protocol file
extends the `BlockingBackend` test fixture. The freeze manifest is unchanged.
Whether to accept this drift remains an open owner decision.

## Facts, targets and hypotheses

**Facts (measured):**

- The pre-fix code counted transport calls as actions and set `last_action`
  before the transport call; PR #18 did not touch those files.
- The full local gate on the rebased tree described above exited 0 with 670 passed / 0 failed /
  2 ignored on the default suite and 2 passed / 0 failed / 0 ignored on the
  separate `--ignored` suite; 0 `test result: FAILED` lines; all four
  cross-targets PASS.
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
