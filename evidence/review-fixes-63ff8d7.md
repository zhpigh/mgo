# Fresh-review remediation evidence (2026-12-06)

## Scope and provenance

- Repository: `https://github.com/zhpigh/mgo`
- Branch: `zhpigh/mgo-phase0`; PR: <https://github.com/zhpigh/mgo/pull/2>.
- Base branch / base SHA: `master` / `1b10bbe5661cf3290ed180b661acf9483dd52b1a`.
- Independent reviewed/frozen head: `63ff8d7be29ecb0cbc6527911ffd2a856a3f8deb`.
- Remediation full-gate-tested source head: `21b3006be0d270865251e01acf1eea5b6a854338`.
- Verified evidence-only head before this CI-evidence docs correction: `1f87748d25a4017e038de3d524a8ee8efd8fe7f5`.
- Prior full-gate-tested source head: `02eaa7c89b434c4d0f3ed8cbfeb1b48aa5458f01`; its evidence-only head was `63ff8d7be29ecb0cbc6527911ffd2a856a3f8deb`.
- Task / dispatch: `task_8b7fecb82611` / `ctx_6cfed827b0d4`.
- Worker Orca session: `8eb87631-e795-4e48-acba-b2906aa637bb`.
- Independent report: `/Users/zhanping/orca/workspaces/mgo/mgo-phase0-review-63ff8d7/docs/reviews/phase0-fresh-review-63ff8d7.md`.

The independent report's F1–F7 findings and the exact-TTL coverage gap were inspected against the local source before remediation. The fixes stay in the existing PR #2 lane. No new reviewer or agent was started, and no result was converted to a pass by rerunning until it passed.

## Finding-to-fix matrix

| # | Confirmed defect | Fix | Deterministic regression / proof |
|---:|---|---|---|
| F1 | Concurrent `Execute` calls could drain another request's queued action and report the wrong outcome. | Queue entries carry a monotonic request ID. Protocol dispatch uses `submit_correlated` plus `drain_correlated`, which removes only the matching entry while preserving serialized backend execution. | `mgo-core::tests::correlated_requests_drain_only_their_own_actions`; `mgo-protocol::tests::concurrent_execute_responses_match_their_requested_actions`; two-connection tap/swipe contract in `tests/integration/mock_contract.py`. |
| F2 | The client's fixed three-second transport timeout could precede a valid 10-second daemon action timeout. | Client connect/read/write timeout is `max(base, requested_action_timeout) + 5s`; a 10,000 ms action therefore receives a 15-second transport deadline. | `mgo-client::tests::transport_timeout_outlives_the_daemon_action_deadline`; CLI contract runs a 3,500 ms mock delay with `timeout_ms=10000`, requires success and elapsed time greater than three seconds, and checks the fake-transport marker remains absent. |
| F3 | A fatal HTTP accept error could hot-loop and retain the listener. | The HTTP serving loop breaks on the first accept error; `serve` then drops the listener. The error policy is extracted as `serve_incoming` for testing. | `mgo-daemon::http::tests::fatal_accept_error_stops_the_http_serving_loop` verifies that the item after an injected fatal error is not consumed. |
| F4 | HTTP RPC accepted arbitrary Host values, cross-origin simple requests and non-JSON content types. | The parser rejects duplicate security-relevant headers. Requests require a loopback Host matching the socket's port, accept only same-origin or absent Origin, and require `application/json` for `/api/rpc`. The same-origin browser UI remains available. | Daemon HTTP validation unit test; mock contract covers cross-origin `text/plain` rejection, arbitrary Host rejection, same-origin `text/plain` rejection and same-origin JSON success. |
| F5 | MCP tools could be enabled by a notification alone or before `notifications/initialized`. | Explicit `AwaitingInitialize → AwaitingInitialized → Ready` lifecycle. `notifications/initialized` advances only after `initialize`; tools are gated until `Ready`. | `mgo-mcp::tests::tools_require_the_complete_initialization_handshake`; stdio contract sends the notification before initialize, verifies tools remain gated after initialize, then verifies tools after the notification. |
| F6 | Evidence described actor identity as validated “end to end.” | Evidence now states that actor identity is scoped to acquisition/reuse and that execute/release authorize possession of the lease ID/fence/session tuple. | Corrected wording in `evidence/phase0-results.md`; no runtime claim was broadened. |
| F7 | Resource documentation implied the nullable renderer metric was mandatory. | Documentation now says “required macOS metrics” and defines `orca_renderer_percent: null` as not identifiable / no renderer observed, optional evidence rather than zero or a missing required metric. | Corrected wording in `docs/rsi.md` and `evidence/disk-governance.md`; resource-policy tests remain unchanged and passing. |
| TTL | Exact `300000 ms` acceptance and MCP schema duplication were not directly covered. | Added exact-maximum acceptance tests in core, protocol and the end-to-end mock contract. MCP's schema maximum now imports `MAX_LEASE_TTL_MS`. | `lease_ttl_accepts_exact_maximum`; `exact_maximum_lease_ttl_is_accepted`; mock-contract acquire/release at exactly `300000`; MCP unit and stdio schema assertions. |

## Lightweight verification

The following non-heavy checks passed after the fixes and before the full gate:

- `cargo fmt --all`
- `cargo fmt --all -- --check`
- `git diff --check`
- `PYTHONDONTWRITEBYTECODE=1 python3 -I scripts/check_docs.py`
- Python AST parsing of `tests/integration/cli_contract.py`, `tests/integration/mcp_contract.py` and `tests/integration/mock_contract.py`
- Complete diff inspection; the source/test/docs increment was committed as `21b3006be0d270865251e01acf1eea5b6a854338`.

Tool versions recorded at 13:46:01 CST:

- rustc `1.98.0 (88d9e12ae 2026-08-18)`
- cargo `1.98.0 (797e8a9bc 2026-08-05)`
- just `1.59.0`
- Python `3.11.9`
- Node `v26.5.0` (available; not required by the check)
- Host: macOS `15.8.1` build `24H32`, Darwin `24.6.0`, arm64

## Heavy-check chronology and resource evidence

### First remediation gate: failed at Clippy

After a passing 13:39:23 CST preflight, the first remediation gate ran at 13:39:35–13:39:37 CST and exited `101`. Disk reported `91156 MiB` free against `4096 MiB` required. Resource preflight reported load `6.71/5.15/5.05`, swap `2676.31/4096 MiB` (65.34%), memory free `42%`, Data `91156.45 MiB` free, active heavy processes `0`, configured caps `2`, renderer `null`, and `ok: true`.

The gate passed formatting and then failed deterministically in `mgo-client` because its new unit test referred to `mgo_core::Action` without a direct dependency:

```text
error[E0433]: cannot find module or crate `mgo_core` in this scope
   --> crates/mgo-client/src/lib.rs:136:21
```

The test now constructs `Request::Execute` and `Request::HumanInput` through the existing `serde_json` dependency; no manifest dependency was added. Raw output is retained at `../target/mgo-just-check-133935.log`, with timing and monitor evidence at `../target/mgo-heavy-time-133935.txt` and `../target/mgo-heavy-monitor-133935.json`. The after-sample at 13:39:37 CST reported load `6.20/5.10/5.03`, swap unchanged at 65.34%, memory free `42%`, Data `91148.46 MiB` free and active heavy processes `0`; raw evidence is at `../target/mgo-resource-after-133935.json` and `../target/mgo-remediation-host-after-133935.txt`.

Emo initially denied the heavy slot at 13:41:35 and 13:41:39 CST because load1 was `22.81 / 21.15`; no heavy command was started. Load then fell below eight for three consecutive samples (`7.11` at 13:43:40, `6.49` at 13:43:55, `5.84` at 13:44:10), after which emo explicitly assigned one slot. These are coordinator/emo status observations, not a substituted resource-script result.

### Authorized full gate: passed

A fresh preflight ran at 13:46:01–13:46:02 CST after explicit slot assignment. Disk reported `91203 MiB` free against `4096 MiB` required. Resource preflight reported load `7.9004/9.9541/8.4595`, swap `2758.5/4096 MiB` (67.346%), memory free `43%`, Data `91203.01 MiB` free, active heavy processes `0`, configured caps `2`, renderer `null`, and `ok: true`. Raw evidence is retained at `../target/mgo-remediation-disk-before-134601.txt`, `../target/mgo-remediation-resource-before-134601.json`, `../target/mgo-remediation-host-134601.txt` and `../target/mgo-remediation-versions-134601.txt`.

Exactly one full gate then ran at 13:46:12–13:46:27 CST (15 seconds), exit `0`:

```sh
MGO_TASK_BUDGET_MIB=2048 CARGO_BUILD_JOBS=2 RUST_TEST_THREADS=2 CMAKE_BUILD_PARALLEL_LEVEL=2 MAKEFLAGS=-j2 PYTHONDONTWRITEBYTECODE=1 just check
```

The gate's own preflight reported `91202 MiB` free, load `7.2202/9.7407/8.4009`, swap `67.346%`, memory free `46%`, Data `91202.24 MiB` free, active heavy processes `0`, caps `2`, renderer `null`, and `ok: true`. Raw command output and exit metadata are retained at `../target/mgo-just-check-134612.log`, `../target/mgo-heavy-time-134612.txt` and `../target/mgo-remediation-heavy-summary-134612.txt`.

Passed stages and counts:

- Disk and resource preflight: passed.
- `cargo fmt --all -- --check`: passed.
- `cargo clippy --workspace --all-targets -- -D warnings`: passed.
- `cargo test --workspace -- --test-threads=2`: **45 passed, 0 failed, 0 ignored** — backend 6, CLI 2, client 1, core 13, daemon 8, MCP library 4, MCP binary 0, protocol 11.
- Doc tests: 0.
- Ignored selection: 0 tests selected, 45 filtered out.
- Docs check: passed.
- Privacy check: 1 focused redaction test passed; no obvious raw-text print path found.
- Daemon/CLI/MCP build: passed.
- All eight integration/preflight scripts passed: daemon smoke, stdio contract, mock/HTTP contract, CLI contract, MCP contract, failure injection, disk preflight tests and resource preflight tests.

The monitor recorded maximum `rustc` jobs `2`, linker drivers `1`, Cargo processes `1`, aggregate compiler jobs `3` (two `rustc` plus one `clang` linker child), and build tools `4`. Its peak rustc sample identifies the mgo process tree as `19998 just → 20104 cargo → 20109/20110 rustc`; the peak build-tool sample adds `20134 clang` under `20110 rustc` and `20136 rustc` under Cargo. The system-wide `max_just_processes: 2` is not evidence that mgo launched two `just` processes; the separate overlap below explains the second one. Raw PID/PPID evidence is retained at `../target/mgo-heavy-monitor-134612.json`.

### After-sample overlap and hold

The immediate host sample at 13:46:27 CST reported load `7.01/9.62/8.37`, swap `2758.50/4096 MiB`, memory free `41%`, and Data available `93,247,924 KiB` (about `91,062 MiB`). Disk preflight passed with `91062 MiB` free. The resource script reported memory free `42%`, Data `91062.41 MiB` free, renderer `null`, and **failed closed** because another heavy process tree was active: `20588:just` and `20622:cargo`. Those PIDs were not the mgo gate, which used `19998 just` and `20104 cargo`. Raw evidence is retained at `../target/mgo-remediation-host-after-134612.txt`, `../target/mgo-disk-after-134612.txt`, `../target/mgo-resource-after-134612.json`, `../target/mgo-resource-after-134612.err` and `../target/mgo-remediation-ps-after-134612.txt`.

The anomaly was reported to emo and the coordinator rather than hidden or converted into a passing after-sample. Emo identified the overlap as the osprey/X PR #32 worker and confirmed that its owner stopped that process tree at 13:47:50 CST. A full cooldown remains in effect until at least 13:49:50 CST and until fresh preflight is below all redlines; no further heavy work is authorized until emo explicitly releases the slot. No process outside the owning worker was killed.

## Exact-head and merge-candidate CI

The evidence-only head `1f87748d25a4017e038de3d524a8ee8efd8fe7f5` was pushed to `zhpigh/mgo-phase0`. Push workflow <https://github.com/zhpigh/mgo/actions/runs/47615096347> passed exact `head-check`; its `merge-candidate` job was skipped for the push event. PR workflow <https://github.com/zhpigh/mgo/actions/runs/47615098998> passed both exact `head-check` and synthetic-merge `merge-candidate`. PR #2 remained `OPEN`, `CLEAN` and `MERGEABLE` against `master`; Greptile Security was neutral. Raw CI metadata and logs are retained at `../target/mgo-ci-1f87748-push.json`, `../target/mgo-ci-1f87748-push.log`, `../target/mgo-ci-1f87748-pr.json`, `../target/mgo-ci-1f87748-pr.log` and `../target/mgo-pr-1f87748-state.json`.

This docs-only correction records those results. Its own pushed head still requires exact-head and merge-candidate CI verification before the final worker report; PR #2 item 63 remains open for a new independent review.

## Preservation and capability boundary

- No real device, credential, account, message or data-changing operation was performed.
- No merge, release or publish was performed.
- No source, Git/worktree, `.agent`, `target`, bytecode or evidence was cleaned or deleted; all raw artifacts remain in place.
- The result is L0 implementation and L1 deterministic mock/sandbox evidence only. Real Android input, frames, UI tree, ADB/scrcpy transport, named-device takeover, latency and production security remain unverified. iPhone and HarmonyOS remain experimental/unverified.
- PR #2 item 63 remains open for a new independent exact-head review after this remediation is pushed and CI completes.
