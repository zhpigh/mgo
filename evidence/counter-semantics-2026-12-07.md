# Backend counter semantics — item 168, PR #24 (2026-12-07)

## Which SHA the gate covers

**Gate pending a window. No gate has run on the new code.** The code, tests and restored historical freeze record described here are commit `640092eab51d9febbb0a681cb459b8a27e27a168`, based on reviewed head `097f0a188e28e0d54d85093430d756a0213b2194`. The aligned candidate is `37e0f380a7595ed56b1f096a060ac08ae2732524`; its merge base is `57914ad9b993aa79d4c2ef279f2bfd8ec08de1de` (master after PR #29). The merge preserved the entire tree of pre-alignment evidence commit `c2417151053386bae74e159b25dc8d5cf6909a30` (tree `c60235f41603018953712543137d2b6ee0918d8e`). The latest independent verdict was **NEEDS CHANGES on `097f0a1`**. Earlier reviews and gates do not cover these changes. This is not an approval or a hosted result.

The trailing local commit updates only this evidence relative to the aligned candidate. Relative to the original code commit, the only changed file is also this evidence. With `HEAD` at that delivery commit, verify with:

```sh
git diff --name-only 37e0f380a7595ed56b1f096a060ac08ae2732524 HEAD
# evidence/counter-semantics-2026-12-07.md
git diff --name-only 640092eab51d9febbb0a681cb459b8a27e27a168 HEAD
# evidence/counter-semantics-2026-12-07.md
git diff --exit-code 640092eab51d9febbb0a681cb459b8a27e27a168 HEAD -- . ':!evidence/counter-semantics-2026-12-07.md'
# empty; exit 0
```

There is no gated SHA or pushed SHA from this fix round. At 12:06 CST the machine-wide slot owner deferred the exact code candidate: memory pressure level 2, one-minute load 11.09, queue position four. No Cargo invocation, mutation test, gate stage, cooldown or slot release took place. Reconfirm the final revision with the slot owner after the master alignment; do not carry the old request forward as authorization. Stage times and exits, default and separate ignored suite totals/FAILED-line counts, four target results, policy string and number of integration scripts run are **not measured**. Do not carry forward old numbers.

## What the changes establish in source

| Observation | Meaning |
|---|---|
| `action_attempts` | Increments on backend dispatch, before waiting for completion. Includes in-flight, refused and timed-out attempts; excludes requests rejected before dispatch. |
| `action_calls` / `last_action` | Count and kind from the same set of successful input executions. A failed attempt updates neither. No successes means `None`. |
| `real_transport_calls` | Real transport boundary invocations, including non-input operations and failures. A mock reports zero. |
| `input_reached_device` | On ADB, derived from at least one successful input transport return. Always false on the mock; not proof of a UI effect. |

1. **Concurrent status.** ADB and the compiled Android mock used to increment an atomic count separately from writing the kind, and sampled them separately. A status read spanning a success could combine two different instants. Each backend now copies the relevant counters under one mutex; success records the count and static action kind together. The lock is not held around ADB subprocesses or the simulated delay. ADB derives the reached flag from the same copy; `MockAndroidBackend::calls()` still returns successful executions. The core `CountingBackend` already takes count and kind from the same locked vector; both `BlockingBackend` doubles already read/write the pair under one mutex. No changes to these doubles were needed. The read-only probe refuses execute, has zero successes, and never sets `last_action`.
2. **Rejection guard.** The invalid-timeout protocol test compares attempts, executions and last successful kind individually before and after rejection. A rejected request need not freeze unrelated status fields. No other whole-object `BackendStatus` equality was found in the Rust or Python sources.
3. **Deadlines.** In `Controller::drain_matching`, failure to acquire the serialized executor by the deadline removes the queued entry and returns `DeadlineExceeded` **before** `backend.execute`. The expired second request adds no attempt. The queued CLI test's **one** attempt belongs to the **first** action, in flight at expiry and completed by the final sample. In the concurrent CLI case, the second request acquires the executor and reaches the mock with insufficient time left; the backend returns `Timeout`. Thus **two attempts, one execution**. Its “never reached” text is a *failure diagnostic* if the two-attempt assertion fails, not the expected outcome. No asserted number changed.
4. **Freeze scope (owner decision, item 169 / e3219).** The [original freeze record](../docs/reviews/wp1-contract-freeze-2026-12-06.md) identifies the WP1 candidate accepted on December 6. This branch restores that file byte-for-byte from the PR base. On merged master the per-file manifest is a **historical snapshot**, not a gate. The Phase 1 contract-path check still applies; this decision does not waive contract compatibility or independent review. The manifest bytes are unchanged by the branch. Manifest matching is **not** reported as a passing check.

## Regression inventory and verification limits

Added `adb::tests::adb_success_snapshot_is_atomic` (Unix, synthetic ADB executable) and `tests::mock_success_snapshot_is_atomic` (mock delay). A one-shot, reader-thread-local `#[cfg(test)]` hook pauses `status()` after sampling the success count. Channels order a successful tap before the reader finishes. On the fixed code all relevant fields are already copied before the hook; the overlapping read must return `(0, None, false)` and a later read `(1, Some("tap"), reached)` with `reached` true only for the ADB fixture. There is no hook in production. This is a deliberately forced interleaving, not a claim that an uninstrumented run observed the race.

Strengthened the existing `tests::unknown_device_and_invalid_timeout_are_rejected` (protocol). For a negative control, retain the test and rejection response but dispatch an attempt on the invalid-timeout path. For the snapshot negative controls, retain the tests and scheduling point, restore the old split storage, and place the hook between the old count and kind reads. Neither these negative controls nor the fixed Rust tests were run in this round; there is **no observed failing or passing output** for them yet.

Existing regressions present in source, not newly certified as passing:

- Android: `adb_backend_fails_closed_without_a_connected_device`, `adb_backend_read_only_discovery_is_not_an_executed_action`, `adb_backend_counts_a_successful_input_as_exactly_one_executed_action`, `executed_action_counter_has_the_same_meaning_for_mock_and_adb`, `adb_backend_reports_input_attempt_while_transport_is_in_flight`, `failed_mock_attempt_is_not_an_executed_action`, `adb_probe_backend_never_claims_input`.
- Core: `serialize_release_and_late_fencing`, `queued_action_deadline_expires_without_execution`.
- Protocol: `post_dispatch_takeover_reports_execution_without_claiming_valid_lease`, `takeover_then_late_action_has_stable_error_code`, `wrong_session_is_rejected_even_when_ids_match`.
- CLI and daemon mock contracts: `tests/integration/cli_contract.py`, `tests/integration/daemon_smoke.py`. The branch also contains the separate item-174 fixture regression `cancel_and_release_succeed_only_when_the_service_confirms`.

## Static checks and historical hash comparison

`rustfmt --check --edition 2024 --config skip_children=true` on the four changed Rust files, Python `ast.parse` on `tests/integration/cli_contract.py`, and `git diff --check 097f0a1 640092e` passed. Tools: rustfmt 1.9.0-stable, rustc 1.98.0 (88d9e12ae), Python 3.11.9, just 1.59.0. Formatting and parsing are not compilation or test results.

```sh
git diff --name-only 57914ad9b993aa79d4c2ef279f2bfd8ec08de1de HEAD -- \
  crates/mgo-core/src/phase1 crates/mgo-protocol/src/phase1 \
  crates/mgo-protocol/test-vectors crates/mgo-core/tests \
  crates/mgo-protocol/tests crates/mgo-core/src/peer_ports.rs
git diff 57914ad9b993aa79d4c2ef279f2bfd8ec08de1de HEAD -- docs/reviews/wp1-contract-freeze-2026-12-06.md
```

Both outputs: **empty**. The first check concerns contract paths, not whole-file matching outside them. For the table, hash each Git revision's file bytes with `git show "$rev:$file" | shasum -a 256`. The historical values are entries in `docs/reviews/wp1-final-file-set-sha256.txt` in the WP1 implementation workspace (174 entries; manifest SHA-256 `3a0a0871fdeaccb96c780c75a5f943b0575af9e543016abe61580977bd848482`).

| File | Historical manifest | Base `57914ad` | Aligned head `37e0f38` (same source as `640092e`) |
|---|---|---|---|
| `crates/mgo-core/src/lib.rs` | `f07da4ae6fe6b433fd81ef768c23cb711750ab98cda582335137ee1c67867b89` | `ec098ae03815bc2bf0e8e9f1e68b4b393280d693918898ca934b963daa81ee4b` | `714f42868bb3c3ac13371b96d23a5e537879a3387bc8f7c53dd03103f8e2cb88` |
| `crates/mgo-protocol/src/lib.rs` | `436ac4418ba06019cd563a11c6cec0afda04cac2823db3e9777c665278b7f742` | `b1c83a5058aadc480aa0379848248a2f4e3c188f943a6da65bf043d57c57c8fe` | `67786467d1b340da4fefc1a4088e4891118f9d5cd9227796b29ae8136467cc44` |

Evidence is limited to source inspection and the static checks above. The intended verification level is compile and deterministic synthetic tests only. No device, credential, account, UI effect, capability upgrade or named-host verification is claimed.
