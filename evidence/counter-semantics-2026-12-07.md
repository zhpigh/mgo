# Backend counter semantics — item 168, PR #24 (2026-12-07)

## Candidate and review status

Round 4 updates the status documentation and desktop presentation in `8e0e8fd138cf854b03c5df24c4405a5b43ac72a8`, based on `93c8e2a6396bd60836a0cb5efe1289fb854f8eaa`. The comparison base remains `57914ad9b993aa79d4c2ef279f2bfd8ec08de1de`. The trailing evidence commit has the same source as `8e0e8fd`, as checked by `git diff --exit-code 8e0e8fd HEAD -- . ':!evidence/counter-semantics-2026-12-07.md'`.

The independent review of `93c8e2a` returned **NEEDS CHANGES** on two claims in the `input_reached_device` documentation:

1. The ADB connection lookup includes emulator serials such as `emulator-5554`. `real_device` means a connected ADB target is present, and successful input transport calls to an emulator contribute to `input_reached_device`. The separate read-only `detect()` probe filters emulator serials when computing its flag. Neither ADB backend flag verifies a physical device.
2. The ADB transport checks the local adb client's exit status; it does not establish that a remote exit-status protocol is in use. A transport `Ok` alone therefore cannot distinguish remote command failure from success or establish that the device shell reported success. This is a source-level limitation, not a result from testing an API 23 device.

The flag records only that an input call returned `Ok` at the transport boundary. It does not establish remote shell success, distinguish a physical device from an emulator, or prove a UI effect. It is cumulative over the backend's lifetime, not tied to one action or to the currently connected target after a switch. It is always false for a mock.

The promise was narrowed, not extended: emulator exclusion and remote exit-status support would require separate capability work and device verification. In `8e0e8fd` the Rust diff is comments only (`git diff --exit-code -I '^[[:space:]]*//' 93c8e2a 8e0e8fd -- crates` prints nothing); no counter expressions or semantics changed. The desktop labels now read “Connected non-mock target” and “Input transport success (lifetime)”. Both show `unknown` for absent or null values and on refresh failure, while retaining explicit `true` and `false` from fresh status.

No independent review covers the round 4 head. A fresh independent review is requested on its exact SHA; this record does not claim a completed review. The approval on `49158b3` and the verdicts on `097f0a1`, `be92116` and `93c8e2a` do not transfer.

## Hosted results for `be92116`

The PR `head-check` and `merge-candidate` jobs completed `just check` successfully in [run 47748248281](https://github.com/zhpigh/mgo/actions/runs/47748248281). The `head-check` covered `be92116` itself and `merge-candidate` tested the synthetic merge tree. The log shows successful compilation, lint, both workspace test suites (default and separate `--ignored`), integration scripts and all four target checks (`x86_64-pc-windows-msvc`, `x86_64-apple-darwin`, `aarch64-apple-ios`, `aarch64-linux-android`). The PR's [phase1-evidence run 47748248277](https://github.com/zhpigh/mgo/actions/runs/47748248277) and both push runs ([47748242904](https://github.com/zhpigh/mgo/actions/runs/47748242904), [47748242720](https://github.com/zhpigh/mgo/actions/runs/47748242720)) also concluded successfully. These runs predate round 3 and contain no negative controls.

## Local eight-stage gate

**Historical partial run on `93c8e2a`: two of eight stages have measured results. No stage has run on the round 4 candidate.**

The two light stages do not compile or test anything and do not occupy the machine-wide heavy build slot, so they were run directly on the round 3 candidate:

| Stage | Check | Measured result |
|---|---|---|
| preflight | `scripts/check_disk.py` | exit 0 — 162400 MiB free against the 8192 MiB required (2x the 4096 MiB task budget) |
| preflight | `scripts/check_resources.py` | exit 0 — `ok=true`, load1 4.0, memory free 48.0%, swap used 5332.9 of 6144 MiB, 0 active heavy processes, no pause reasons |
| policy | `scripts/check_docs.py` | exit 0 — gate document, resource policy, justfile stages, workflow evidence and Phase 1 fixtures present |
| policy | `scripts/check_integration_scripts.py` | exit 0 — verified `integration-array=15`, `behavioural-scripts=14`, `harness-importers=10`, `separate-gate=source_drop_contract.py` |
| policy | `scripts/check_skill_package.py` | exit 0 — 14 `--phase1` MCP tools, 12 `--desktop` MCP tools, 12 default MCP tools, 14 CLI commands, 12 desktop CLI commands, 46 CLI flags |
| policy | `scripts/check_source_drop.py` | exit 0 — 15 features, 22 declared paths verified present |
| policy | `bash scripts/check_privacy.sh` | exit 0 — 512 repository files scanned, no findings, redaction regression present in source, no tracked `.env` files |

The six heavy stages — `lint`, `cross-target`, `test` (default suite), `test` (separate `--ignored`
suite), `build-daemon` and `integration` — did **not run** locally on `93c8e2a`. There are no stage
exit codes, elapsed times, per-stage logs, suite totals or cross-target results for them. The
integration-script count quoted above is the count the policy gate *verifies against the declared
block*; it is not the result of running the integration scripts themselves.

No Cargo command ran locally on `93c8e2a` or in round 4.

## What the changes establish in source

| Observation | Meaning |
|---|---|
| `action_attempts` | Increments on backend dispatch, before waiting for completion. Includes in-flight, refused and timed-out attempts; excludes requests rejected before dispatch. |
| `action_calls` / `last_action` | Count and kind from the same set of successful input executions. A failed attempt updates neither. No successes means `None`. |
| `real_transport_calls` | Real transport boundary invocations, including non-input operations and failures. A mock reports zero. |
| `input_reached_device` | On ADB, whether any input transport call returned `Ok` over the backend's lifetime. Always false on the mock; not proof of remote shell success, physical-device delivery, or a UI effect. |

1. **Concurrent status.** ADB and the compiled Android mock used to increment an atomic count separately from writing the kind, and sampled them separately. A status read spanning a success could combine two different instants. Each backend now copies the relevant counters under one mutex; success records the count and static action kind together. The lock is not held around ADB subprocesses or the simulated delay. ADB derives the reached flag from the same copy. `MockAndroidBackend::calls()` now counts only successful executions; the full PR base (`57914ad`) incremented it before refusal or timeout checks. The core `CountingBackend` already takes count and kind from the same locked vector; both `BlockingBackend` doubles already read/write the pair under one mutex. No changes to these doubles were needed. The read-only probe refuses execute, has zero successes, and never sets `last_action`.
2. **Rejection guard.** The invalid-timeout protocol test compares attempts, executions and last successful kind individually before and after rejection. A rejected request need not freeze unrelated status fields. No other whole-object `BackendStatus` equality was found in the Rust or Python sources.
3. **Deadlines.** In `Controller::drain_matching`, failure to acquire the serialized executor by the deadline removes the queued entry and returns `DeadlineExceeded` **before** `backend.execute`. The expired second request adds no attempt. The queued CLI test's **one** attempt belongs to the **first** action, in flight at expiry and completed by the final sample. In the concurrent CLI case, the second request acquires the executor and reaches the mock with insufficient time left; the backend returns `Timeout`. Thus **two attempts, one execution**. Its “never reached” text is a *failure diagnostic* if the two-attempt assertion fails, not the expected outcome. No asserted number changed.
4. **Freeze scope (owner decision, item 169 / e3219).** The [original freeze record](../docs/reviews/wp1-contract-freeze-2026-12-06.md) identifies the WP1 candidate accepted on December 6. This branch restores that file byte-for-byte from the PR base. On merged master the per-file manifest is a **historical snapshot**, not a gate. The Phase 1 contract-path check still applies; this decision does not waive contract compatibility or independent review. The manifest bytes are unchanged by the branch. Manifest matching is **not** reported as a passing check.

## Regression inventory and verification limits

Added `adb::tests::adb_success_snapshot_is_atomic` (Unix, synthetic ADB executable) and `tests::mock_success_snapshot_is_atomic` (mock delay). A one-shot, reader-thread-local `#[cfg(test)]` hook pauses `status()` after sampling the success count. Channels order a successful tap before the reader finishes. On the fixed code all relevant fields are already copied before the hook; the overlapping read must return `(0, None, false)` and a later read `(1, Some("tap"), reached)` with `reached` true only for the ADB fixture. There is no hook in production. This is a deliberately forced interleaving, not a claim that an uninstrumented run observed the race.

Round 3 moves the connection lookup before the counters copy. The transport lookup takes its own mutex, scans the serial map and clones the device ID. Sampling connection state earlier is safe because it is independent of the action counters. The executed count, last action and device reach still come from one locked copy, taken before `after_success_count_sampled()`.

The new `adb_status_leaves_counters_unlocked_during_transport_lookup` installs a one-shot, test-only probe on the calling thread. The probe runs inside the transport state lock and uses `try_lock()` on the backend counters. It records the result for an assertion after `status()` returns. A missing probe fails the same assertion. The test has no threads, sleeps or timing window.

The guard was checked outside the repository, with a standalone `rustc --edition 2024 --test`
build of the same probe mechanism and the same two lock orderings: the fixed order recorded
`Some(true)` and the wide order recorded `Some(false)`, both as expected. A second standalone
program confirmed that `std::sync::Mutex::try_lock` returns `WouldBlock` for a mutex the same
thread already holds, and succeeds when uncontended. This establishes that the new regression
distinguishes the two orderings and is not vacuous. It establishes nothing about the crate as a
whole: the crate's own test target has not been compiled or run.

## Negative controls (unexecuted)

The off-tree `item-168-fix3-negative-controls.patch` contains three independent messages. Each passed `git apply --check` against the round 3 candidate. The invalid-timeout mutant now passes `Action` by value inside the returning error branch. Standalone `rustc 1.98.0` accepted that ownership pattern with exit 0 and no diagnostics. The crate test targets and their mutants were not compiled or run in round 3.

| Mutant | Expected failure (reasoning only, no observed output) |
|---|---|
| A — ADB split success storage | `adb_success_snapshot_is_atomic` samples zero executions before the hook, then reads `Some("tap")` after the writer completes. The assertion expects the overlapping `last_action` to be `None`. |
| B — wide ADB lock scope | `adb_status_leaves_counters_unlocked_during_transport_lookup` records `Some(false)` because `status()` holds the counters lock when the probe runs. The assertion expects `Some(true)`. |
| C — dispatch on invalid timeout | `unknown_device_and_invalid_timeout_are_rejected` sees `rejected.action_attempts == 1` with a pre-request count of zero. The failing mock executes no successful action and the protocol still returns `invalid_action`. |

## Existing regressions

The following regressions predate round 3:

- Android: `adb_backend_fails_closed_without_a_connected_device`, `adb_backend_read_only_discovery_is_not_an_executed_action`, `adb_backend_counts_a_successful_input_as_exactly_one_executed_action`, `executed_action_counter_has_the_same_meaning_for_mock_and_adb`, `adb_backend_reports_input_attempt_while_transport_is_in_flight`, `failed_mock_attempt_is_not_an_executed_action`, `adb_probe_backend_never_claims_input`.
- Core: `serialize_release_and_late_fencing`, `queued_action_deadline_expires_without_execution`.
- Protocol: `post_dispatch_takeover_reports_execution_without_claiming_valid_lease`, `takeover_then_late_action_has_stable_error_code`, `wrong_session_is_rejected_even_when_ids_match`.
- CLI and daemon mock contracts: `tests/integration/cli_contract.py`, `tests/integration/daemon_smoke.py`. The branch also contains the separate item-174 fixture regression `cancel_and_release_succeed_only_when_the_service_confirms`.

## Static checks and historical hash comparison

`rustfmt --check --edition 2024 --config skip_children=true` on `adb.rs` and `transport.rs` and `git diff --check` passed in round 3. The standalone ownership check concerns only the scratch example. The earlier patch's broken call cannot serve as evidence of an assertion failure.

```sh
git diff --name-only 57914ad9b993aa79d4c2ef279f2bfd8ec08de1de HEAD -- \
  crates/mgo-core/src/phase1 crates/mgo-protocol/src/phase1 \
  crates/mgo-protocol/test-vectors crates/mgo-core/tests \
  crates/mgo-protocol/tests crates/mgo-core/src/peer_ports.rs
git diff 57914ad9b993aa79d4c2ef279f2bfd8ec08de1de HEAD -- docs/reviews/wp1-contract-freeze-2026-12-06.md
```

Both outputs: **empty**. The first check concerns contract paths, not whole-file matching outside them. For the table, hash each Git revision's file bytes with `git show "$rev:$file" | shasum -a 256`. The historical values are entries in `docs/reviews/wp1-final-file-set-sha256.txt` in the WP1 implementation workspace (174 entries; manifest SHA-256 `3a0a0871fdeaccb96c780c75a5f943b0575af9e543016abe61580977bd848482`).

| File | Historical manifest | Base `57914ad` | Round 4 source `8e0e8fd` |
|---|---|---|---|
| `crates/mgo-core/src/lib.rs` | `f07da4ae6fe6b433fd81ef768c23cb711750ab98cda582335137ee1c67867b89` | `ec098ae03815bc2bf0e8e9f1e68b4b393280d693918898ca934b963daa81ee4b` | `ad9c521dabc25b3879289e1bb554659d2511d3cb4fa934badea3d06aa11b62af` |
| `crates/mgo-protocol/src/lib.rs` | `436ac4418ba06019cd563a11c6cec0afda04cac2823db3e9777c665278b7f742` | `b1c83a5058aadc480aa0379848248a2f4e3c188f943a6da65bf043d57c57c8fe` | `67786467d1b340da4fefc1a4088e4891118f9d5cd9227796b29ae8136467cc44` |

Round 4 verification is limited to source inspection, standalone formatting and diff checks, and seven synthetic refresh cases against the desktop script in Node. No Cargo command, local gate stage, negative control, browser session or device test ran in round 4. Hosted evidence for `be92116` remains separate; neither record claims a UI effect, a capability upgrade or named-host verification.
