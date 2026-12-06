# Phase 1 SDK phone-socket contract lane evidence (2026-12-07)

## Scope and exact revisions

- Repository: <https://github.com/zhpigh/mgo>
- Original delivery branch: `zhpigh/prove-sdk-phone-path`, frozen at
  `af58a045f810ec710302eba1b84d719d270973a9` (draft PR #22)
- Merged tree: draft PR #25, head `954f6b4c04eb9c7dfbf0b6ef4790bd1dc3b69fcc`,
  base `master` `cc34dc532af8ef5da2bab0c9ad538c2fa7e2f86a`
- Merge candidate for the `pull_request` lanes:
  `b03c3af86870427080aeb2b08d4fdfa0fbbb2f8c`
  (`Merge 954f6b4c04eb9c7dfbf0b6ef4790bd1dc3b69fcc into
  cc34dc532af8ef5da2bab0c9ad538c2fa7e2f86a`)
- Compile/test channel: hosted `exact-head-and-merge-candidate` and
  `phase1-evidence` workflows on GitHub-hosted runners.
- Host resource guard before the local heavy runs:
  `MGO_TASK_BUDGET_MIB=2048 python3 scripts/check_resources.py` → `"ok": true`.
  Local heavy commands used `-j 2`, `CARGO_BUILD_JOBS=2`,
  `RUST_TEST_THREADS=2`.

## Delivery

The daemon side of the eight closed phone routes was already proven over a real
loopback socket by `tests/integration/phone_api_contract.py`. This delivery
adds the **SDK** half: an out-of-tree consumer builds against `sdk/mgo-sdk` and
drives `MgoSdk::phone` over a real socket to a live
`mgo-daemon --backend phone` listener.

### Files changed (5, all additive except one SDK file)

- `sdk/mgo-sdk/src/lib.rs` — additive re-exports and additive
  `MgoSdk::phone_with_api_version`
- `sdk/example-phone-socket/Cargo.toml` — second out-of-tree workspace
- `sdk/example-phone-socket/README.md`
- `sdk/example-phone-socket/src/main.rs` — thin SDK driver over `TcpTransport`
- `tests/integration/sdk_phone_socket_contract.py` — the contract

No frozen path, root `Cargo.toml`, workflow, justfile, or
`scripts/check_docs.py` was touched by this delivery.

## Transport decision: Option A

Re-export the existing `mgo_harness::phase1::TcpTransport` (and
`tcp_transport_from_env`, `PHONE_API_VERSION`, `DEFAULT_PHONE_API_TIMEOUT_MS`)
from `mgo-sdk`. `mgo-harness` is already an `mgo-sdk` dependency, so this adds
**no new dependency** and no root `Cargo.toml` edit.

Versioning policy checked in `sdk/mgo-sdk/README.md` ("Versioning policy"):

> * The major version of `SDK_API_VERSION` tracks the frozen WP1 protocol major.
> * Within a major, additive methods and additive re-exports are minor releases. Removing or changing the meaning of an existing method, type, or error field is a major release.

The additive re-export and the additive `MgoSdk::phone_with_api_version` are
therefore minor releases, not a major bump. `MgoSdk::phone` keeps its
version-pinned signature and delegates to the new method. The new method is
necessary rather than optional: `phone()` hardcodes `PHONE_API_VERSION`, so
without an explicit-version entry point the wrong-`api_version` refusal is
unreachable through the SDK and the `protocol_version_incompatible` /
`not_sent` case could not be proved.

Why A rather than B: `TcpTransport` already exists, the re-export drags no new
dependency, and the README policy permits additive re-exports. B would prove
more about the SDK's existing surface (that a consumer with only the SDK can
implement `CommonClient` over a `TcpStream`); A proves the convenience path and
keeps the SDK as the single transport entry point. No desktop surface was added.

## What the contract proves

`tests/integration/sdk_phone_socket_contract.py` keeps two refusal classes
distinct:

- **Pre-transport (SDK).** `sdk_local_refusals`: unknown field (closed-DTO
  decode), oversized body (the SDK's own `MAX_PHONE_API_REQUEST_BYTES` check)
  and wrong `api_version` (the SDK version check) are refused with
  `invalid_request` / `protocol_version_incompatible`, `retryable == false`,
  `delivery == not_sent`. A following `claim_open` on the same daemon succeeds,
  proving the daemon authority was untouched.
- **On the wire (daemon).** `daemon_wire_refusal`: a raw 65,537-byte line
  bypasses the SDK and is refused by the daemon's own line-length bound with
  `invalid_request`. The SDK's bound and the daemon's bound are the same
  constant (`65_536`), so an oversized body cannot reach the daemon through the
  SDK; the raw-socket write is the honest separate proof of the daemon's bound.
  Then a `claim_open` body with `session_generation: 0` is valid for the SDK's
  closed DTO, so the SDK serializes and sends it; the daemon's authority
  rejects it and the SDK reports `invalid_request` with
  `delivery == response_received`, distinguishing a daemon refusal from a
  pre-transport `not_sent`. A following `claim_open` succeeds.
- **All eight routes.** `sdk_route_walk`: `recover`, `claim_open`, `submit_ai`,
  `dispatch_next`, `human_takeover`, `submit_human`, `release_human_grant`,
  `emergency_fence` in the daemon's required order. Asserts `recovered`,
  `claim_opened`, `ai_admission` (`admitted`), `dispatched`
  (`state == completed`, `was_dispatched == true`,
  `operation_id == 11111111-1111-1111-1111-111111111111`), `human_takeover`
  (decision `rejected`, `broker_unavailable`), `human_action_not_authorized`
  with `delivery == response_received` for submit/release, and
  `emergency_fence` (decision `fenced`, `journaled == true`). A
  `backend_disconnected` or `not_sent` outcome is a failure.

The contract has no skip path: a missing daemon binary, failed bind, failed
cargo build, or missing driver marker fails it.

## The contract cannot pass without running the driver (stale-artifact check)

The concern is that the out-of-tree driver is built with its own `[workspace]`
and `CARGO_TARGET_DIR` points at the shared repo `target/`, so a cached driver
could make a later run pass without executing. It cannot:

- `run_driver` creates a **fresh** `tempfile.TemporaryDirectory`, writes a fresh
  manifest, and copies the current `sdk/example-phone-socket/src/main.rs` into
  it on every call (`tests/integration/sdk_phone_socket_contract.py:126-149`).
- It runs `cargo run --quiet --manifest-path <temp>/Cargo.toml` with the calls
  on stdin (`:156-170`). `cargo run` always **executes** the target after
  ensuring it is built; a cached binary is still executed. There is no
  "up to date, skip execution" path.
- The driver prints `SDK_PHONE_SOCKET_OK` from `main` at runtime
  (`sdk/example-phone-socket/src/main.rs:82`). `run_driver` requires that exact
  marker as the **last non-empty stdout line** and fails otherwise
  (`tests/integration/sdk_phone_socket_contract.py:176-180`). A run that did
  not execute the driver produces no marker and fails.
- It also parses the first stdout line as JSON and requires the result list
  length to equal the number of calls (`:181-187`), and each call's outcome is
  asserted. A stale binary with different behaviour would fail those
  assertions, not pass them.

So the marker is a runtime execution proof, not a build-artifact check. The
reviewer should look at `run_driver`'s `cargo run` invocation and the
`SDK_PHONE_SOCKET_OK` assertion; no stale artifact can produce a pass without
the driver running.

## Pre-registration lane evidence on `af58a04`

All four runs completed `success`. Every log has
`grep -c "test result: FAILED"` = **0**.

| Run | Workflow / event | Checked out | Jobs |
| --- | --- | --- | --- |
| 47687587374 | `exact-head-and-merge-candidate` / push | `af58a045f810ec710302eba1b84d719d270973a9` | head-check (merge-candidate skipped: not a `pull_request` event) |
| 47687592064 | `exact-head-and-merge-candidate` / pull_request | head-check `af58a045f810ec710302eba1b84d719d270973a9`; merge-candidate `d49bb7df28f7a56d878b014def06908695de6c1e` (`refs/pull/22/merge`) | head-check, merge-candidate |
| 47687587454 | `phase1-evidence` / push | `af58a045f810ec710302eba1b84d719d270973a9` | phase1 compile and test evidence |
| 47687592133 | `phase1-evidence` / pull_request | `d49bb7df28f7a56d878b014def06908695de6c1e` (`refs/pull/22/merge`) | phase1 compile and test evidence |

Test totals, default and `--ignored` reported separately (58 cargo targets per
invocation):

| Run | Job / step | Suite | Passed | Failed | Ignored |
| --- | --- | --- | --- | --- | --- |
| 47687587374 | head-check / `just check` | default | 666 | 0 | 2 |
| 47687587374 | head-check / `just check` | `--ignored` | 2 | 0 | 0 |
| 47687592064 | head-check / `just check` | default | 666 | 0 | 2 |
| 47687592064 | head-check / `just check` | `--ignored` | 2 | 0 | 0 |
| 47687592064 | merge-candidate / `just check` | default | 666 | 0 | 2 |
| 47687592064 | merge-candidate / `just check` | `--ignored` | 2 | 0 | 0 |
| 47687587454 | `test` step | default | 666 | 0 | 2 |
| 47687587454 | `ignored-tests` step | `--ignored` | 2 | 0 | 0 |
| 47687592133 | `test` step | default | 666 | 0 | 2 |
| 47687592133 | `ignored-tests` step | `--ignored` | 2 | 0 | 0 |

Cross-target in all four runs: PASS `x86_64-pc-windows-msvc`
(`mgo-backend-windows`), `x86_64-apple-darwin` (`mgo-backend-macos`),
`aarch64-apple-ios` (`mgo-phone-runtime`), `aarch64-linux-android`
(`mgo-phone-runtime`). Policy in the evidence runs: PASS `check_docs.py`,
`check_skill_package.py`, `check_source_drop.py`, `check_privacy.sh`.

**CI gap on `af58a04`, stated honestly:** the new contract was not in the lane
array yet. `grep -c sdk_phone_socket_contract` was **0** in all four `af58a04`
lane logs. The contract passed locally, but CI did not exercise it. That gap is
closed on the merged tree below.

## Post-registration lane evidence on `954f6b4` (PR #25)

The coordinator applied the two registration lines on the merged tree:
`sdk_phone_socket_contract.py` after `sdk_contract.py` in the workflow
`scripts=(...)` array, and `python3
tests/integration/sdk_phone_socket_contract.py` after the `sdk_contract.py`
line in the `justfile` `integration` recipe, plus the count-gate registration.

- Run **47690087378**, `exact-head-and-merge-candidate` / pull_request:
  head-check checked out `954f6b4c04eb9c7dfbf0b6ef4790bd1dc3b69fcc`;
  merge-candidate checked out
  `b03c3af86870427080aeb2b08d4fdfa0fbbb2f8c`. Both `Run just check` steps
  succeeded. Both ran
  `python3 tests/integration/sdk_phone_socket_contract.py` and printed
  `SDK phone socket contract: PASS: …`. Default suite 666 passed / 0 failed /
  2 ignored and the separate `--ignored` invocation 2 passed / 0 failed / 0
  ignored, 58 targets per invocation, in **each** job. `test result: FAILED`
  count 0.
- Run **47690087352**, `phase1-evidence` / pull_request: checked out
  `b03c3af86870427080aeb2b08d4fdfa0fbbb2f8c` (merge candidate). The
  `integration` step reports
  `integration-result: PASS sdk_phone_socket_contract.py`;
  `grep -c sdk_phone_socket_contract` in that log is **3** (array listing plus
  result line), closing the earlier zero. Default suite 666 passed / 0 failed /
  2 ignored; separate `--ignored` run 2 passed / 0 failed / 0 ignored; 58
  targets. `test result: FAILED` count 0. Cross-target: four PASS. Policy:
  PASS `check_docs.py`, `check_integration_scripts.py`,
  `check_skill_package.py`, `check_source_drop.py`, `check_privacy.sh` — the
  count gate is now in the policy step and passes.
- Push runs **47690071853** (`exact-head-and-merge-candidate`) and
  **47690071893** (`phase1-evidence`) also completed `success`.

The full integration list in the `phase1-evidence` run: `harness.py`,
`daemon_smoke.py`, `stdio_contract.py`, `mock_contract.py`,
`phone_api_contract.py`, `desktop_api_contract.py`, `cli_contract.py`,
`mcp_contract.py`, `failure_injection.py`, `disk_preflight_test.py`,
`resource_preflight_test.py`, `skill_package_contract.py`, `sdk_contract.py`,
`sdk_phone_socket_contract.py`, `source_drop_contract.py` — all PASS.

## Counts and the `check_docs.py` conflict

Merged-tree counts after all registrations land: **14 array entries / 13
behavioural scripts / 9 harness importers**. The importer count is 9 both
before and after this registration line because it is read from the files, not
from the array. The gate's `scripts/check_integration_scripts.py` derives and
checks these numbers; it PASSed on `b03c3af`.

`scripts/check_docs.py` conflicted between master and PR #23. The merged tree
took PR #23's side: the comment now says the source-drop contract is "not one
of the behavioural contract scripts above" and notes the count is derived and
checked by `scripts/check_integration_scripts.py`, instead of master's
hand-typed "eleven". It is a comment-only change with no behavioural effect and
does not touch this delivery's files.

## Gate configuration: two different claims

Two claims must not be conflated:

1. **This branch did not modify the gate.** `git diff origin/master --
   .github/workflows justfile` is empty on the delivery branch. That is a
   statement about this branch's edits only.
2. **This branch ran the same gate as master.** The `pull_request` lanes check
   out the merge candidate, so they run master-plus-this-branch's workflow; the
   `exact-head-and-merge-candidate` lane checks the head against the merge
   candidate explicitly. The coordinator measured both and confirmed no target
   was dropped or widened: four cross-target targets and all policy steps
   (now five, including the count gate) ran in the lanes above. That is the
   claim that is evidence about what was tested.

## Pending

- Independent review returning a verdict on the exact head that merges
  (`954f6b4` or the then-current PR #25 head / merge candidate), not on
  `af58a04`.
- The coordinator owns the merged tree's commits. This evidence document is
  prepared but untracked on the frozen delivery branch; the coordinator should
  add it to the merged tree if it is to ship.

## Limitations

- No real device, credential, account, or external service: the daemon runs the
  mock Android backend.
- The re-exported `TcpTransport` is the documented non-production,
  unauthenticated loopback JSON-lines adapter; it is not a production
  authenticated transport.
- The wrong-`api_version`, unknown-field and oversized-body refusals are local
  (pre-transport) by design; the contract labels them as such rather than
  claiming the daemon enforced them.
