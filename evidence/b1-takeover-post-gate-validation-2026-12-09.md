# B1 takeover: post-gate lease validation, and the release startup window — 2026-12-09

## Identity

- Branch `zhpigh/fix-b1-takeover-timestamps`.
- Git HEAD `27068dff3913937098ca24f8e779934080ad1a5a` — this is the **baseline** SHA.
  All three files below are **uncommitted** in the worktree (no commit, push or merge was
  performed; that needs separate owner authorisation). An acceptance conclusion must
  therefore be drawn against the worktree state, not against `27068df`.
- rustc/cargo `1.98.0`; macOS SDK 26.2.
- ADB `1.0.41`, platform-tools `37.0.1-15733141`,
  SHA-256 `1811e253b21b12cbfda7201ebaf86c10e7ddcb5c606a7a81f7c82b4c429c2d3b`,
  18,844,128 bytes.
- `just check`: **not run** — `check_disk.py` / `check_resources.py` fail closed without
  `MGO_TASK_BUDGET_MIB`, and the heavy stages would compete with parallel lanes on a host
  whose load average was 130–390 during this work. The three suites below were run instead.
- No real-device operation of any kind: no `adb` invocation, no connection to a phone, no
  input injection, no app install/uninstall, no account-data change.

## Defect (before)

`human_takeover` validated the claim lease against the timestamp carried by the request,
but the biometric presence gate that precedes that validation blocks for up to eight
seconds. The daemon's renewal tick fires inside that window and slides the lease's
`issued_at` forward, so the request's own timestamp no longer describes the lease being
validated and `validate_claim` reads it as "before the lease was issued"
(`NotGranted` → `stale_claim`).

Measured matrix given by the coordinator and confirmed against the source:

| Delay before takeover | Outcome |
|---|---|
| immediate | rejected, `human_credential_invalid` (8 s gate timeout) |
| 2.0 s | rejected, `stale_claim` |
| 5.5 s | accepted, scope `["tap","swipe","release"]`, `grant_id=human-grant-1`, fence epoch 1 → 2 |

The defect is in `crates/mgo-daemon/src/host_runtime/runtime.rs` (`human_takeover`), not in
any frozen contract: `crates/mgo-core/src/phase1/claim.rs` and
`crates/mgo-protocol/src/phase1/` were read only.

## Change

Three files, all inside the editable set (`host_runtime/**`, `launch_mac/**`):

- `crates/mgo-daemon/src/host_runtime/runtime.rs` (+79 / −1)
  - New `SessionRuntime` field `post_gate_now: Mutex<Option<Arc<dyn Fn() -> MonotonicMillis
    + Send + Sync>>>`, with setter `set_post_gate_clock`. It is deliberately **not** a
    `RuntimeConfig` field: `RuntimeConfig` is constructed by 12 sites in frozen backend
    crates, and adding a field there would break them.
  - `human_takeover` (line 1013) now validates the lease against the later of the
    caller-supplied `now` and the clock re-read **after** the presence gate:
    `let fenced_now = max(now, clock())`. `commit_fence` is called with `now: fenced_now`
    (the `at:` field keeps the request's `requested_at`).
  - New `ai_excluded_by_human_grant(at) -> bool` — the same exclusivity rule `submit_ai`
    applies, exposed so a caller can refuse AI work before asking for a second biometric.
- `crates/mgo-daemon/src/host_runtime/tests.rs` (+217)
  - `RenewingVerifier`: renews the lease from **inside** `verify_and_consume`, i.e. literally
    inside the presence-gate window, then lets the gate pass. The production clock seam is
    injected as a fixed `MonotonicMillis(5_000)`. The "renewal happens during the gate wait"
    condition is therefore guaranteed, not probabilistic — no sleeping.
  - `a_lease_renewed_during_the_presence_gate_does_not_refuse_a_legitimate_takeover`
  - `a_lease_that_expired_before_the_presence_gate_is_still_refused`
- `crates/mgo-daemon/src/launch_mac/phone.rs` (+16) — two wirings:
  1. line ~470, right after `SessionRuntime::new`: the real clock is connected to the
     runtime's post-gate seam,
     `runtime.set_post_gate_clock(Arc::new(move || post_gate_clock.context().now))`.
  2. line ~678, inside the stdio `PhoneApiRequest::SubmitAi` branch, **before** `Consent::obtain`:
     `if runtime.ai_excluded_by_human_grant(ctx.at) { return Err(ErrorCode::HumanActionNotAuthorized); }`

### Why this does not relax expiry determination

The seam only ever moves the validation point **forward** — `max(now, clock())` can never
move it backwards, and it does not touch the expiry comparison itself. Therefore:

- an expired lease still fails `now >= claim.expires_at` (`Expired` → `stale_claim`);
- a revoked or superseded lease still fails the identity comparison;
- a lease whose window has genuinely closed is still refused;
- `issued_at` is **not** slid on renewal, so the frozen test
  `phone_api_server::tests::a_renewal_extends_the_same_lease_without_changing_any_epoch`
  (which asserts `expires_at - issued_at` stays exactly 15,000) is unaffected and still passes;
- only the case "the request predates the *current* lease window" changes.

The staleness bound is bounded by the renewal interval: the daemon renews every
`renewal_interval()` = 5 s, and the lease lifetime is 15 s, so the gap the seam absorbs is
at most one renewal interval (5 s) — bounded well inside the 8 s presence gate.

## Regression — real output, before the fix

With the fix body temporarily replaced by `let fenced_now = now;` (the pre-fix behaviour):

```
running 4 tests
test host_runtime::tests::a_lease_that_expired_before_the_presence_gate_is_still_refused ... FAILED
test host_runtime::tests::a_lease_renewed_during_the_presence_gate_does_not_refuse_a_legitimate_takeover ... FAILED
test host_runtime::tests::lease_renewal_refuses_a_lease_held_by_another_session ... ok
test phone_api_server::tests::a_renewal_never_extends_a_lease_held_by_another_session ... ok

---- host_runtime::tests::a_lease_that_expired_before_the_presence_gate_is_still_refused stdout ----
thread 'host_runtime::tests::a_lease_that_expired_before_the_presence_gate_is_still_refused' panicked at crates/mgo-daemon/src/host_runtime/tests.rs:2421:5:
assertion failed: matches!(decision, mgo_core::phase1::human::HumanTakeoverDecision::Rejected
    { error: ErrorCode::StaleClaim, .. })

---- host_runtime::tests::a_lease_renewed_during_the_presence_gate_does_not_refuse_a_legitimate_takeover stdout ----
thread 'host_runtime::tests::a_lease_renewed_during_the_presence_gate_does_not_refuse_a_legitimate_takeover' panicked at crates/mgo-daemon/src/host_runtime/tests.rs:2358:13:
the takeover must be accepted, but it was refused with StaleClaim
note: run with `RUST_BACKTRACE=1` environment variable to display a backtrace

test result: FAILED. 2 passed; 2 failed; 0 ignored; 0 measured; 92 filtered out; finished in 0.03s
```

## Regression — real output, after the fix

```
running 4 tests
test host_runtime::tests::a_lease_that_expired_before_the_presence_gate_is_still_refused ... ok
test host_runtime::tests::a_lease_renewed_during_the_presence_gate_does_not_refuse_a_legitimate_takeover ... ok
test host_runtime::tests::lease_renewal_refuses_a_lease_held_by_another_session ... ok
test phone_api_server::tests::a_renewal_never_extends_a_lease_held_by_another_session ... ok

test result: ok. 4 passed; 0 failed; 0 ignored; 0 measured; 92 filtered out; finished in 0.02s
```

## Suites (reported separately, not added together)

| Suite | Command | Result |
|---|---|---|
| `mgo-daemon` lib | `CARGO_TARGET_DIR=/tmp/mgo-release-target CARGO_BUILD_JOBS=2 RUST_TEST_THREADS=2 cargo test -p mgo-daemon --lib -- --test-threads=2` | **96 passed / 0 failed** (includes both new regressions) |
| `mgo-backend-android` lib | `CARGO_TARGET_DIR=/tmp/mgo-release-target CARGO_BUILD_JOBS=2 RUST_TEST_THREADS=2 cargo test -p mgo-backend-android --lib -- --test-threads=2` | **35 passed / 0 failed** |
| `mgo-backend-android` `transport::trust` filter | `... cargo test -p mgo-backend-android --lib transport::trust -- --test-threads=2` | **9 passed / 0 failed; 26 filtered out** |

Daemon integration targets (`cargo test -p mgo-daemon --test hosted_lane_lease --test http_console`):
`hosted_lane_lease` **4 passed / 0 failed**, `http_console` **5 passed / 0 failed**.

Static analysis on the final tree:

- `cargo fmt -p mgo-daemon -- --check`: exit 0.
- `cargo clippy -p mgo-daemon --all-targets -- -D warnings`: exit 0. Clippy first rejected a
  `type_complexity` on the new test's runtime handle; a `RuntimeHandle` type alias fixed it
  without changing behaviour.

## A/B comparison: hand-written vs `sha2` SHA-256 (release, interleaved)

`python3 -I /tmp/mgo-takeover-run/measure_startup.py <artifact> --port <p>`, A = hand-written
`6a6076c5…`, B = `sha2` `0ff7d628…`, pre-registered interleaving A1 B1 A2 B2 A3 B3:

| Run | `startup_to_http_s` | `loadavg_at_measurement` |
|---|---|---|
| A1 | 2.115 | 49.71 / 64.00 / 95.57 |
| B1 | 1.884 | 48.90 / 63.35 / 94.97 |
| A2 | 1.245 | 49.05 / 62.91 / 94.44 |
| B2 | 2.212 | 51.57 / 62.98 / 94.10 |
| A3 | 1.583 | 51.21 / 62.72 / 93.82 |
| B3 | 2.693 | 50.89 / 62.27 / 93.30 |

All six bound successfully with empty `stderr_tail`. At load avg 50–64 the two are **not
distinguishable**: the ranges overlap heavily and B is marginally slower here. This does not
contradict the debug profile, where the hand-written primitive is an order of magnitude
slower (31–50 s) — in release, SHA-256 is no longer the dominant startup cost.

**Operational finding.** Running the probes back-to-back without a gap produced four
"never bound" results out of six: the daemon exited with rc=2 and printed
`ownership_uncertain`. Cause, confirmed by a controlled experiment: the machine-wide launch
lock `/private/tmp/mgo-usb-launch-v1.lock` is still held by the previous daemon instance
when the next probe starts. Reproduced deterministically by holding the lock with one
daemon and running the probe. With ~4 s of settling time between runs, all six bound. A
harness must therefore treat `ownership_uncertain` with rc=2 as "the previous instance has
not exited", not as a startup failure or an implementation defect.

## Release artifact

- Command: `CARGO_TARGET_DIR=/tmp/mgo-release-target CARGO_BUILD_JOBS=2 cargo build --release -p mgo-daemon --bin mgo-daemon`
- Elapsed: 19 m 41 s (host load 85–95 during the build).
- Path: `/tmp/mgo-release-target/release/mgo-daemon` — 5,239,056 bytes, mtime 2026-12-09 14:48:58.
- SHA-256: `6a6076c54e839cc43460a086d1402c47c3e7eb46cf7bb830c4acd237162c9320`
- **This artifact contains the hand-written SHA-256, not the `sha2` crate.** Cargo fingerprinted
  `mgo-backend-android` at 13:59:42 and reused that rlib; the sibling lane's `trust.rs` edit
  landed at 14:31:19, after the fingerprint. Verified independently with the coordinator's
  call-graph script `verify_trust_impl.sh`, which prints
  `hand-rolled: trust::sha256 inlines its own compression (no compress256 call)`.
  The `trust.rs` as built is the HEAD version, SHA-256
  `ec7ec79dd50a425c18b0d8dd4e1f11d29219e0220e33079a241a11618aaac61f`.
- The fix is compiled in: `set_post_gate_clock` and `ai_excluded_by_human_grant` are both
  present in the linked binary.

## Startup timing (release, real 18.8 MB adb, no device contacted)

`python3 -I /tmp/mgo-takeover-run/measure_startup.py <artifact> --port 38871|38872|38873`
(same CLI as the acceptance harness; stdin is one end of a Unix socketpair, which the
daemon's caller peer check requires; no launch is ever requested):

| Run | `startup_to_http_s` | `loadavg_at_measurement` |
|---|---|---|
| 1 (`--port 38871`) | 2.461 | 129.22 / 160.43 / 186.76 |
| 2 (`--port 38872`) | 2.067 | 128.88 / 159.84 / 186.40 |
| 3 (`--port 38873`) | 1.461 | 128.88 / 159.84 / 186.40 |

`stderr_tail` was empty on all three runs.

An independent probe of the same daemon measured two instants (`/tmp/mgo-timing/timeline.py`):
HTTP first answering 1.548 / 1.865 / 2.081 / 4.348 / 4.546 s (median 2.081 s) and the stdio
loop first answering 1.526 / 1.843 / 2.065 / 4.348 / 4.492 s (median 2.065 s), at load
avg 265. The stdio instant is the one that bounds the AI window.

**Controlled comparison.** The identical CLI with an 84-byte stub `adb` (trivial SHA-256)
gives HTTP ready 0.073–0.424 s (median 0.347 s) and stdio ready 0.060–0.346 s
(median 0.262 s). The difference (≈1.7 s at the median) is the cost of hashing the
18.8 MB binary on the startup path. In **release** this does not consume the 12 s AI
window; the window had ≈9.9 s (median) / ≈7.5 s (worst observed) remaining when the stdio
loop became ready. In a **debug** build the same hash takes tens of seconds and the window
closes before the port exists, which is why the release artifact is required.

SHA-256 throughput on the 18,844,128-byte `adb`, release profile, three runs:

| Implementation | Elapsed | Throughput |
|---|---|---|
| hand-written (`trust.rs` as built) | 3.14 / 3.76 / 4.81 s | 4.8–5.7 MB/s |
| `sha2` 0.10.9 crate | 2.26 / 2.04 / 2.54 s | 7.1–8.8 MB/s |
| system `shasum` | 2.89 s | — |

All three agree on `1811e253b21b12cbfda7201ebaf86c10e7ddcb5c606a7a81f7c82b4c429c2d3b`.
These figures carry host-load noise (load avg 238–291 during the measurement) and are not
clean-machine numbers.

The real `verify_configured_adb()` path was also timed directly in a release-profile
standalone bench against the `sha2` tree: 1.73 / 1.99 / 2.07 / 2.28 / 2.83 s
(6.3–10.4 MB/s).

## AI exclusivity pre-check

The pre-check returns exactly `ErrorCode::HumanActionNotAuthorized`, whose wire string is
`human_action_not_authorized`, and it runs **before** `Consent::obtain`, so no second
Touch ID is popped. `submit_ai` still makes the same check at admission; the pre-check is
an addition, not a replacement.

Ordering note for the acceptance harness: `SubmitAi` tests `Instant::now() >= until` at
`launch_mac/phone.rs:644-646` **before** the exclusivity pre-check at `:678-686`. `until` is
fixed at serve entry (`:404`) to `launch_window()` = 12 s, so both `trusted_adb` and the
presence gate (up to 8 s) consume the window. If startup plus the wait for the owner's
Touch ID exceeds 12 s, the AI leg will observe `deadline_exceeded` rather than an
exclusivity refusal. The harness must therefore dispatch the AI leg as soon as the takeover
is accepted, and record `takeover_gate_wait_s` and `ai_window_remaining_at_leg4_s`
separately. Moving the human-exclusion check ahead of the deadline check is a product
semantics change and was **not** made here — it requires owner authorisation.

## Not done

- No real-device verification of any kind; the six-leg acceptance has not been run.
- No commit, push or merge. The three changed files remain uncommitted in the worktree.
- `just check` not run as a whole (see Identity). The policy stage of that gate was run
  against this evidence file (`check_docs.py`, `check_source_drop.py`, `check_privacy.sh`
  all exit 0), and `cargo fmt --check` plus `cargo clippy -D warnings` were run for
  `mgo-daemon`.
- The `sha2` swap and the path+inode+mtime+size hash cache in
  `crates/mgo-backend-android/src/transport/trust.rs` were **not** done by this lane: that
  file is in the frozen "Phone backends" path, and the hash cache is a trust-semantics
  change outside the scope of this item.
- `scripts/check_trust_impl.sh` was **not** added to the repository — the acceptance script
  is kept at `/tmp/mgo-takeover-run/verify_trust_impl.sh` pending owner authorisation.
- iPhone and HarmonyOS remain unverified.
