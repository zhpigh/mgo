# Frozen-head review fixes (2026-12-06)

## Scope and provenance

- Repository: `https://github.com/zhpigh/mgo`
- Branch: `zhpigh/mgo-phase0`
- Reviewed/frozen head: `a41ceb7e81763d555ded06b949992747e20d657c`
- Base branch and base SHA: `master` / `1b10bbe5661cf3290ed180b661acf9483dd52b1a`
- Resumed task: `task_45abae1a210e`
- Resumed dispatch: `ctx_b0da1a613e13`
- Resumed worker Orca session: `8eb87631-e795-4e48-acba-b2906aa637bb`
- Previous checkpoint task / dispatch / session: `task_a1a9cf8cd204` / `ctx_3863366d9b88` / `98163982-be3e-4fe1-93b6-9ad1a8c76e7e`
- PR: <https://github.com/zhpigh/mgo/pull/2>
- Verified evidence-only head before this docs-only correction: `2ade815f121c6848561ea8e6c36d62972fe83ff2`.

The independent review of the frozen head confirmed the ten defects below. This worker did not start another reviewer and did not merge or release. The fixes were applied to the existing advanced mock-work branch without resetting or rewriting it. Old-head failure evidence is the independent review's confirmed findings at `a41ceb7e81763d555ded06b949992747e20d657c`; new-head evidence is the focused regression and command results below. No failing result was converted to a pass by rerunning until it passed.

## Finding-to-fix matrix

| # | Confirmed frozen-head defect | Fix | Focused regression / proof |
|---:|---|---|---|
| 1 | Raw redaction ran before typed dispatch and could corrupt numeric fields. | Wire input is parsed as typed `Request` JSON first. Redaction is applied only to logged/serialized observation copies through `redact_action`; typed action values are not mutated. | `mgo-protocol::tests::numeric_fields_are_not_redacted_before_dispatch`; `text_never_persisted_or_echoed`; privacy check. |
| 2 | `Execute` could report execution when `drain_one` returned `Ok(false)`. | Drain result is the explicit `DrainOutcome::{NotQueued, Executed { lease_valid }}` enum. `NotQueued` maps to `action_not_queued`; execution is never inferred from a boolean default. | Core dequeue/takeover tests exercise `NotQueued`; protocol dispatch maps it explicitly to `action_not_queued`. |
| 3 | `drain_one` revalidated after backend side effects and could return `InvalidLease` after execution. | Lease validation occurs before dispatch. Backend outcome is returned separately from a post-dispatch lease-validity check as `executed_but_lease_invalidated`. | `mgo-core::tests::expiry_during_execution_reports_side_effect_and_invalid_lease_separately`; `takeover_race_invalidates_active_result`; `mgo-protocol::tests::post_dispatch_takeover_reports_execution_without_claiming_valid_lease`. |
| 4 | Device identity was discarded on lease/session operations and actor identity was ignored on acquire. | Device IDs are carried and checked on acquire, release, execute, status, backend, takeover, human, pause/resume and reconnect requests. Leases carry actor identity; reuse by a different actor is rejected. | `mgo-protocol::tests::actor_identity_is_returned_and_mismatch_is_rejected`; `unknown_device_and_invalid_timeout_are_rejected`; `wrong_session_is_rejected_even_when_ids_match`; `mgo-core::tests::actor_identity_is_carried_and_reuse_is_actor_scoped`. |
| 5 | `PressKey` free text was logged unredacted. | `PressKey` and `InputText` observations are replaced with `[redacted]`; raw requests are not logged. | `mgo-protocol::tests::text_never_persisted_or_echoed`; daemon `action_logging_is_redacted`; `scripts/check_privacy.sh`. |
| 6 | `--stdio` could bind TCP first and exit, and banners/logs could pollute stdout. | Stdio selection suppresses TCP binding regardless of argument order. Diagnostics go to stderr; stdout contains protocol lines only. | `tests/integration/stdio_contract.py`: no TCP bind, stderr mock-only banner, exact single-line stdout, oversized request response, partial-EOF response. |
| 7 | Line reads could allocate beyond 64 KiB and shutdown behavior was incomplete. | Daemon, HTTP, CLI stdin and daemon-client responses use bounded `fill_buf`/`consume` readers. EOF, timeout and oversized input return stable errors and close the stream; TCP accept failure drops the listener. | Daemon `line_reader_handles_eof_and_enforces_limit`; `malformed_and_large_requests_are_rejected`; `tests/integration/failure_injection.py`; `tests/integration/stdio_contract.py`; client/CLI unit tests. |
| 8 | Backends advertised nonexistent `ScreenStream`. | Android mock and read-only probe capability lists no longer include `ScreenStream`; docs and HTTP status report only implemented mock/probe capabilities. | `mgo-backend-android::tests::mock_capabilities_are_explicit_and_not_real_device`; `adb_probe_backend_never_claims_input`; `tests/integration/mock_contract.py`. |
| 9 | Late-action smoke used obsolete malformed action JSON and asserted only failure. | Smoke uses the normalized action envelope and exact `device_id`, lease, fence and session fields. It requires `invalid_lease` and proves backend action count and last-action state are unchanged. | `tests/integration/daemon_smoke.py` late-action assertions before/after backend status. |
| 10 | CLI release used the wrong fencing token and an offline backendless controller. | CLI sends daemon-backed requests with device/session identity and the actual returned fence. Lease IDs and fencing tokens are independent counters, making token confusion detectable. | `tests/integration/cli_contract.py`: acquire/release, second lease with `lease_id != fence`, wrong-fence rejection with no ownership/backend change, valid release, stale-action rejection; `mgo-core::tests::serialize_release_and_late_fencing`. |

## Previous worker checkpoint verification

The commands and results in this section were recorded before the performance-release resume. They are retained as checkpoint evidence; the resumed worker's final exact-head results are recorded separately below.

Tool versions recorded for the previous checkpoint:

- rustc `1.98.0 (88d9e12ae 2026-08-18)`
- cargo `1.98.0 (797e8a9bc 2026-08-05)`
- just `1.59.0`
- Python `3.11.9`
- Node `v26.5.0` (available; not required by the Rust check)

Focused commands already run after the fixes:

- `cargo fmt --all` — passed.
- `cargo test -p mgo-protocol` — passed, 8 unit tests and 0 doc tests.
- `cargo check --workspace --all-targets` — passed.
- `cargo test --workspace` — passed, including the final added protocol regression: 36 unit tests, 0 failed, 0 ignored; 0 doc tests.
- `cargo clippy --workspace --all-targets -- -D warnings` — passed, including the final added protocol regression.
- `cargo build -p mgo-daemon -p mgo-cli -p mgo-mcp` — passed.
- `python3 tests/integration/daemon_smoke.py` — passed.
- `python3 tests/integration/stdio_contract.py` — passed.
- `python3 tests/integration/mock_contract.py` — passed.
- `python3 tests/integration/cli_contract.py` — passed.
- `python3 tests/integration/mcp_contract.py` — passed.
- `python3 tests/integration/failure_injection.py` — passed.

Previous worker checkpoint full-check command:

```sh
MGO_TASK_BUDGET_MIB=2048 just check
```

Result: **passed**. Preflight reported 141,912 MiB free against a 4,096 MiB high watermark. Format, clippy with warnings denied, all 36 workspace unit tests, ignored-test selection, docs/privacy checks, daemon/CLI/MCP builds and all seven integration/preflight scripts passed. Detailed stage output and final disk observations are recorded in `phase0-results.md`, which also records the final exact-head and merge-candidate CI results.

## Resumed verification

The first resumed `MGO_TASK_BUDGET_MIB=2048 just check` at 2026-12-06 01:30:39 CST passed disk/resource preflight and then failed at `cargo fmt --all -- --check` on the expired-lease regression formatting in `crates/mgo-core/src/lib.rs`. No clippy, test, build or integration stage ran. The formatting was corrected deterministically; lightweight `cargo fmt --all -- --check` and `git diff --check` then passed. The heavy slot was released to emo with before/after resource metrics, and the required cooldown elapsed at 01:32:39 CST before the next full check was requested.

The second resumed `MGO_TASK_BUDGET_MIB=2048 just check` ran at 2026-12-06 01:33:23–01:33:29 CST. Preflight, formatting, clippy and test compilation passed; `mgo-protocol` then reported 8 passed / 1 failed in `invalid_lease_ttl_is_rejected_without_state_change`. The failing core-level assertion demonstrated that an extreme TTL was accepted: `acquire_ai(Duration::from_millis(u64::MAX), ...)` returned a lease. Zero TTL was already rejected, but there was no shared maximum. The remediation adds `mgo_core::MAX_LEASE_TTL_MS = 300_000`, rejects zero or above-maximum TTLs before state mutation, imports that constant in `mgo-protocol`, and adds `mgo-core::tests::lease_ttl_bounds_are_enforced_without_state_change` for zero, maximum-plus-one and `u64::MAX` plus unchanged ownership/lease state. Lightweight `cargo fmt --all -- --check` passed; no heavy command has run after this fix.

The same second attempt retained an old monitor result of compiler jobs `3` / build tools `4` while configured caps were `2`. The monitor mixed `rustc` and linker drivers and retained no PID/PPID evidence, so the observation was not proof of Cargo `rustc` fan-out above two. The configuration was verified at two in `justfile` and CI, and the test command explicitly used two test threads. The replacement monitor separates `rustc`, linker drivers, Cargo and just and records peak PID/PPID samples. The original result remains retained.

After explicit emo slot assignment and fresh preflight, the final resumed `MGO_TASK_BUDGET_MIB=2048 CARGO_BUILD_JOBS=2 RUST_TEST_THREADS=2 CMAKE_BUILD_PARALLEL_LEVEL=2 MAKEFLAGS=-j2 just check` ran at 2026-12-06 13:07:27–13:07:37 CST and passed with exit `0`: format, clippy, all 38 workspace unit tests, ignored selection, docs/privacy, builds and all integration/preflight contracts. The replacement monitor resolved the earlier anomaly: maximum `rustc` jobs were `2`; aggregate compiler jobs `3` were two `rustc` processes plus one `clang` linker child; build tools `4` were `just`, Cargo, two `rustc`, and `clang`. No actual `rustc` fan-out exceeded two. Raw output and PID/PPID evidence are retained at `../target/mgo-just-check-130715.log` and `../target/mgo-heavy-monitor-130715.json`. Cooldown began at 13:07:37 CST.

The full-gate-tested source head `02eaa7c89b434c4d0f3ed8cbfeb1b48aa5458f01` passed exact-head CI on both push and PR events, and the PR event passed merge-candidate CI. The verified evidence-only head `2ade815f121c6848561ea8e6c36d62972fe83ff2` passed exact `head-check` and synthetic-merge `merge-candidate` in PR workflow <https://github.com/zhpigh/mgo/actions/runs/47611818887>; push workflow <https://github.com/zhpigh/mgo/actions/runs/47611814618> passed exact `head-check`, with `merge-candidate` skipped for the push event.

## Capability boundary

These fixes establish L0 code paths and L1 deterministic mock/sandbox contracts only. They do not establish real Android input, ADB/scrcpy transport, frame streaming, UI tree, named-device takeover, latency, production security or recurring device CI. Mock marker tests prove that mock mode does not invoke fake or real `adb`/`scrcpy` transports. No physical device was established; no real account/message/data-changing test was performed. iPhone and HarmonyOS remain experimental/unverified.
