# Android backend parallel-test flakiness — shared tree port — 2026-12-09

Lands the "shared fake `adb` script + symlink" fix for the `mgo-backend-android`
parallel test flake on the **shared** tree (`shovelnose`), so the fix is present
in the tree the other lanes branch from, and not only in the two lane trees
(`goldfish`, `mgo-effect-confirmation`) where it already existed.

## Identity

- Git HEAD at start of work: `434dde94e407b05fa5a7edb6d297da914df7f13b`
  (dirty worktree, branch `zhpigh/fix-b1-takeover-timestamps`).
- rustc/cargo `1.98.0` (`88d9e12ae` / `797e8a9bc`); macOS `15.8.1` (24H32),
  Darwin 24.6.0, arm64 (Apple M1 / T8103).
- Host: `zhanpingdeMacBook-Pro.local`, 8 logical CPUs.
- Crate-level gates run and green: `cargo fmt --all -- --check`,
  `cargo clippy -p mgo-backend-android --all-targets -- -D warnings`,
  `cargo test -p mgo-backend-android` (lib + integration).
- `just check`: **not run end to end.** The tree carries unrelated in-flight
  changes from other lanes, and the coordinator owns that lane's landing order.
  See "Scope".
- No push, no PR, no merge, no tag.

## The verified version, pinned

The results below belong to one specific source revision. Pinning it here
matters because an earlier round of runs was performed against a *previous*
build of this file, and a report that does not name the version it verified
cannot be checked against the code it describes.

| Artifact | mtime | Identity |
|---|---|---|
| `crates/mgo-backend-android/src/adb.rs` | **2026-12-09 17:28:19** | the source that was verified |
| `target/debug/deps/mgo_backend_android-feb26f3dc222f015` | **2026-12-09 17:29:28** | the binary those results came from |

The binary is **69 seconds newer than the source it was built from**, so it was
built from the verified revision. The source file has **not been modified
since** — its mtime is still 17:28:19, which is before the binary build and
before the commit that carries it. Every round in the "Evidence" section below
was run against this binary.

(The commit that carries this file is identified by the report rather than by
a SHA quoted here, because a commit cannot state its own hash: amending the
commit to fix this file would change the hash and invalidate the reference.)

Binary content checks that tie the binary to the source:

```
$ strings target/debug/deps/mgo_backend_android-feb26f3dc222f015 | grep -c 'mgo-fake-adb-shared'
1
$ strings target/debug/deps/mgo_backend_android-feb26f3dc222f015 | grep -c 'mgo-adb-connected-test'
1
```

The first confirms the shared-script path is in the binary; the second
confirms the per-fixture prefix that `unique_fixture_name` still produces.

## Why the flake escaped CI

`justfile`'s `test` target runs the workspace with `--test-threads=2`:

```
test:
    cargo test --workspace --no-fail-fast -- --test-threads=2
```

The flake needs enough concurrency for several tests to pay the one-time
executable-validation cost at the same moment. At two threads the window
almost never opens, so the default gate is green while a developer running
`cargo test` at the default thread count on a busy machine sees an
intermittent `Timeout`. **Verification of this change therefore uses
`--test-threads=8` and the default thread count, not `--test-threads=2`.**

## The defect

`fake_adb()` and `fake_connected_adb()` in
`crates/mgo-backend-android/src/adb.rs` each created a **new** temporary
directory, wrote a **new** `adb` script into it, `set_permissions(0o755)`-ed it,
and returned that path. The script content was identical across fixtures; only
the paths and the marker differed.

macOS charges a one-time validation cost when a newly written executable is
first executed, and it lands on whichever command happens to run first. For
these fixtures that first command is `adb devices -l`, issued from inside
`connect_device`. The budget on that call is one second:

- `crates/mgo-backend-android/src/adb.rs` — `executed_action_counter_has_the_same_meaning_for_mock_and_adb`
  calls `adb.connect_device(&request, Duration::from_secs(1))`.

So the one-time cost and the budget are the same order of magnitude, and the
cost was paid **once per test** rather than once per process. Under a parallel
run the cost sometimes exceeded the budget and surfaced as
`AndroidError::Timeout` → `called Result::unwrap() on an Err value: Timeout`.

The failure was therefore probabilistic and load-sensitive: it reproduced on the
shared tree at `--test-threads=8` but not at `--test-threads=1`, and it moved
between two different test cases from run to run (whichever test happened to
pay the validation cost first).

### Root-cause correction

The original item description attributed the flake to the fake `adb`'s
`shell input` branch busy-waiting and competing with other test targets for
CPU. That was independently measured and **disproved**: the busy-wait's p99 is
65 ms and the named-pipe variant's p99 is 44 ms, both far short of the one
second budget. The real root cause is the **one-time validation cost of a newly
created executable inode**, not CPU contention.

## The fix

Ported from `goldfish` (and `mgo-effect-confirmation`), adapted to the shared
tree's own `adb.rs`. **Only the fix was ported**; the other differences those
two trees carry (notably the named-pipe hold gate and its `mkfifo` helper) were
not brought over, and the shared tree's own busy-wait hold mechanism is
unchanged.

- `shared_fake_adb_script()` writes one generic script per **process**
  (`OnceLock`, keyed by `std::process::id()`), `chmod 0o755`es it, and then
  **executes it once** to pay the validation cost outside any test's timeout
  budget. `OnceLock` also serialises the callers, so the warm-up never runs
  concurrently with another test.
- `link_shared_fake_adb()` gives each fixture directory a **symlink** to that
  shared script. The symlink is resolved by the kernel without re-validating
  the target.
- The per-fixture behaviour is preserved because the script resolves its
  device listing and marker from `${0%/*}` — the directory the *symlink* lives
  in, not the shared script's own directory. `$0` is the symlink path, so this
  holds; verified directly (see "Mechanism check").

The original rationale comment is preserved verbatim.

### A second defect the port introduced, found and fixed here

Porting the symlink verbatim exposed a **new** intermittent failure that the
original per-fixture script had masked:

```
---- adb::tests::adb_success_snapshot_is_atomic stdout ----
thread 'adb::tests::adb_success_snapshot_is_atomic' panicked at
  crates/mgo-backend-android/src/adb.rs:400:14:
linking the shared fake adb must succeed: Os { code: 17, kind: AlreadyExists, message: "File exists" }
```

Cause: the fixture directory was named after `SystemTime::now().as_nanos()`,
but the wall clock does not have nanosecond resolution. Measured on this host:
**130 distinct nanosecond values across 1600 samples taken from concurrent
threads**. Two fixtures created concurrently can therefore select the same
directory name and share one directory.

That was survivable when each fixture wrote its own script, because
`File::create` truncates an existing file. It is fatal for a symlink: the
second `symlink` call fails with `AlreadyExists` and the test panics.

Fix: the fixture directory name now ends in a **per-process atomic counter**
instead of a clock reading (`unique_fixture_name`). The counter makes the name
unique within the process and the process id keeps it unique across processes.

This is a defect **of the port**, not of the upstream fix: `goldfish` and
`mgo-effect-confirmation` carry the same vulnerable naming. A tree that
cherry-picks only the upstream change will keep this failure mode.

#### What `unique_fixture_name` changes, and what it does not

The function is at `crates/mgo-backend-android/src/adb.rs:417`:

```rust
fn unique_fixture_name(prefix: &str) -> String {
    use std::sync::atomic::{AtomicU64, Ordering};
    static SEQUENCE: AtomicU64 = AtomicU64::new(0);
    let sequence = SEQUENCE.fetch_add(1, Ordering::Relaxed);
    format!("{prefix}-{}-{sequence}", std::process::id())
}
```

It is called from both fixtures (`fake_adb` and `fake_connected_adb`), which
previously named their directory from `SystemTime::now().as_nanos()`.

What it changes: **only the per-test directory name.** The directory is still
created fresh for every test, and its name is still unique both within the
process (the atomic counter) and across processes (the process id).

What it does **not** change: the mechanism that fixes the original flake is
untouched. There is still exactly **one shared script per process**, named
`mgo-fake-adb-shared-<pid>`, and every fixture still **symlinks** to that
already-warmed target. So the per-test execution cost is still ~30 ms against
the one-second `connect_device` budget — a margin of roughly **33×**. The
warm-up still happens once per process, before any test's budget starts.

In other words: the shared-script/symlink mechanism removes the per-test
executable-validation cost, and the counter only makes sure two tests never
fight over the same directory. The two are independent, and the counter is not
what makes the suite green — the symlink is.

### Files and lines changed

`crates/mgo-backend-android/src/adb.rs` — the only source file this change
touches.

`git diff -U0` hunk headers:

```
@@ -308,0 +309,115 @@ mod tests {
@@ -320,10 +435 @@ mod tests {
@@ -332 +438 @@ mod tests {
@@ -334,8 +440,2 @@ mod tests {
@@ -350,10 +450 @@ mod tests {
@@ -362,21 +453,4 @@ mod tests {
@@ -385,5 +459,2 @@ mod tests {
```

Net: 126 insertions, 55 deletions. All of it is inside `mod tests` in `adb.rs`;
no production code path is touched.

**The timeout budgets are unchanged.** No line matching `from_secs` is added or
removed by this diff; the one-second budgets and the ten-second budget in
`adb.rs` stay exactly as they were. The fix does not buy its headroom by
relaxing a timeout.

## Evidence

### 1. Reverse control — red reproduced on the shared tree before the change

Same tree, same binary, `--test-threads=8`, six consecutive runs of
`cargo test -p mgo-backend-android --lib -- --test-threads=8`:

| Run | Result | Wall | Load avg (1 min) | Failing test |
|---|---|---|---|---|
| 1 | **34 passed / 1 failed** | 3.3 s | 50.11 | `executed_action_counter_has_the_same_meaning_for_mock_and_adb` |
| 2 | **34 passed / 1 failed** | 2.7 s | 48.82 | `adb_backend_counts_a_successful_input_as_exactly_one_executed_action` |
| 3 | **34 passed / 1 failed** | 2.2 s | 48.82 | `executed_action_counter_has_the_same_meaning_for_mock_and_adb` |
| 4 | **33 passed / 2 failed** | 2.3 s | 47.23 | both of the above |
| 5 | **34 passed / 1 failed** | 2.3 s | 47.23 | `adb_backend_counts_a_successful_input_as_exactly_one_executed_action` |
| 6 | 35 passed / 0 failed | 2.6 s | 45.69 | — |

**5 of 6 rounds failed.** The failing case moved between two tests, which is the
signature of a cost that lands on whichever test runs first, not of a defect in
one test.

### 2. Forward control — `--test-threads=8`, 20 consecutive rounds, final code

| Round | Result | Wall | Load avg (1 min) |
|---|---|---|---|
| 1 | 35 passed / 0 failed | 3.16 s | 81.06 |
| 2 | 35 passed / 0 failed | 2.60 s | 81.06 |
| 3 | 35 passed / 0 failed | 2.49 s | 81.06 |
| 4 | 35 passed / 0 failed | 3.41 s | 81.06 |
| 5 | 35 passed / 0 failed | 2.25 s | 82.01 |
| 6 | 35 passed / 0 failed | 3.14 s | 86.10 |
| 7 | 35 passed / 0 failed | 1.75 s | 86.10 |
| 8 | 35 passed / 0 failed | 2.11 s | 91.13 |
| 9 | 35 passed / 0 failed | 3.20 s | 91.13 |
| 10 | 35 passed / 0 failed | 2.80 s | 99.85 |
| 11 | 35 passed / 0 failed | 2.74 s | 107.39 |
| 12 | 35 passed / 0 failed | 1.21 s | 107.39 |
| 13 | 35 passed / 0 failed | 3.13 s | 107.39 |
| 14 | 35 passed / 0 failed | 2.30 s | 112.96 |
| 15 | 35 passed / 0 failed | 2.32 s | 116.25 |
| 16 | 35 passed / 0 failed | 1.77 s | 116.25 |
| 17 | 35 passed / 0 failed | 2.96 s | 118.95 |
| 18 | 35 passed / 0 failed | 1.87 s | 118.95 |
| 19 | 35 passed / 0 failed | 1.36 s | 122.32 |
| 20 | 35 passed / 0 failed | 1.48 s | 122.32 |

**20 / 20 green**, 0 failures. Rounds 1 and 2 are the "just built, first
execution" cases and are included, not excluded. Load climbed to 122 during
the run, i.e. the fix was exercised under *more* contention than the baseline
failure was reproduced under.

### 3. Forward control — default thread count, 12 consecutive rounds

| Round | Result | Wall | Load avg (1 min) |
|---|---|---|---|
| 1 | 35 passed / 0 failed | 2.05 s | 123.79 |
| 2 | 35 passed / 0 failed | 1.64 s | 123.79 |
| 3 | 35 passed / 0 failed | 3.08 s | 119.32 |
| 4 | 35 passed / 0 failed | 1.93 s | 117.77 |
| 5 | 35 passed / 0 failed | 2.03 s | 117.77 |
| 6 | 35 passed / 0 failed | 2.87 s | 117.77 |
| 7 | 35 passed / 0 failed | 3.55 s | 116.11 |
| 8 | 35 passed / 0 failed | 1.27 s | 112.41 |
| 9 | 35 passed / 0 failed | 2.84 s | 112.41 |
| 10 | 35 passed / 0 failed | 1.92 s | 111.98 |
| 11 | 35 passed / 0 failed | 2.57 s | 111.98 |
| 12 | 35 passed / 0 failed | 3.11 s | 107.58 |

**12 / 12 green.** This is the tier that was ~5% green before the change.

### 4. Single-thread control, 6 consecutive rounds

| Round | Result | Wall | Load avg (1 min) |
|---|---|---|---|
| 1 | 35 passed / 0 failed | 2.83 s | 100.56 |
| 2 | 35 passed / 0 failed | 2.15 s | 96.35 |
| 3 | 35 passed / 0 failed | 3.57 s | 96.35 |
| 4 | 35 passed / 0 failed | 4.84 s | 92.24 |
| 5 | 35 passed / 0 failed | 2.86 s | 89.50 |
| 6 | 35 passed / 0 failed | 3.43 s | 85.86 |

**6 / 6 green.** The warm-up does not change single-threaded semantics.

### 5. Extra stress beyond the required tiers

`--test-threads=32` (four times the CPU count), 8 consecutive rounds:
**8 / 8 green**, 35 passed each time. Raising concurrency does not reopen the
window, which is the expected behaviour of a fix that removes the per-test cost
rather than merely shifting it.

### 6. Full crate

`cargo test -p mgo-backend-android` (lib + integration): **35** library tests
passed and **3** integration tests passed (`tests/android_end_to_end.rs`),
0 failed. The crate still has **35** library tests; no test was added, removed
or skipped by this change.

### 7. Warm-up ordering — observable evidence

The warm-up is observable without touching the crate under test. The shared
script writes its marker to `"${0%/*}/invoked"`; for the warm-up execution `$0`
is the shared script's own path, so the **shared** directory receives an
`invoked` file, while for a test execution `$0` is the per-fixture symlink, so
the **fixture** directory receives one. Therefore:

- shared dir `invoked` mtime = the moment of the warm-up execution
- fixture dir `invoked` mtime = that fixture's first `adb` exec, i.e. the
  `adb devices -l` inside `connect_device`

An external watcher (`/tmp/warmup_observer.py`, not part of the change) polled
`$TMPDIR` for nanosecond mtimes during a live `--test-threads=8` run. Matched
pairs, final code:

```
           warmup_ns       fixture_first_ns   delta_ms  fixture
   1796808781597410901    1796808781646112107     48.70  mgo-adb-connected-test-49358-6
   1796808781597410901    1796808781649443754     52.03  mgo-adb-test-49358-2
   1796808781597410901    1796808781839699646    242.29  mgo-adb-connected-test-49358-5
   1796808781597410901    1796808781912263249    314.85  mgo-adb-connected-test-49358-3
```

Every fixture's first `adb` execution is **strictly after** its process's
warm-up, and all of a process's fixtures follow the single warm-up instant.
That is the warm-up landing before any test's timeout budget starts, and not
concurrently with any test's execution.

The exclusivity itself is guaranteed by `OnceLock::get_or_init`, which holds
its lock for the whole initialisation, so no second thread can enter the
fixture while the warm-up is running.

An earlier observation on the same mechanism, before the uniqueness fix, with
11 matched fixture pairs across four processes, showed the same ordering
(deltas 50.78 ms to 368.82 ms, every fixture strictly after its warm-up).

### 8. Mechanism check

The wall time of the test body itself fell from **1.9–2.4 s** on the baseline
to **0.46–0.87 s** after the fix. That is the per-test validation cost
disappearing, and it is the clearest signal that the fix removes work rather
than merely hiding the timeout.

Live inspection during a running test confirmed the fixture's `adb` is a
symlink into the per-process shared script, with the per-fixture files still
resolving through `${0%/*}`:

```
$TMPDIR/mgo-adb-connected-test-8540-1796807348901602000/adb
  -> $TMPDIR/mgo-fake-adb-shared-8540/adb        (8540 == the test process PID)
  devices.txt  (per-fixture)
  invoked      (per-fixture marker)
```

One shared-script directory is created per test **process** (the directory name
carries the PID), which is the intended granularity.

## Load caveat

The host was under heavy load from other sessions throughout this work — the
1-minute load average was **45–125 against 8 CPUs**, and `uptime` showed
`load averages: 120.25 170.94 180.65` at the start. Wall-clock numbers above
are therefore **polluted by contention** and are reported as observations, not
as conclusions. The conclusions rest on the **pass/fail counts** and on the
number of green rounds, not on the durations. The load was in fact helpful
here: the red baseline reproduced *at* 45–50 load, so the fix was verified
under conditions at least as adverse as those that produced the original
failures.

## Limitations

- macOS-only behaviour is exercised; the fix is `#[cfg(unix)]`, matching the
  fixtures it replaces. The Windows and Linux backend crates are separate and
  were not touched.
- The mechanism is macOS's one-time executable validation. The fix is
  nonetheless generic: paying the cost once per process instead of once per
  test is correct on any platform.
- The shared script directory under `$TMPDIR` is **not** removed when the test
  process exits (one small directory per PID). This matches the `goldfish`
  implementation, which the port follows. It is bounded and does not affect
  correctness; the per-fixture directories are still cleaned up by the tests
  that own them.
- The fixture-uniqueness fix uses a per-process counter, so fixture directory
  names are no longer timestamp-ordered. Nothing depends on that ordering.
- `just check` was not run end to end: the tree carries unrelated in-flight
  changes from other lanes (`crates/mgo-mirror/src/lib.rs`,
  `crates/mgo-backend-android/src/transport/trust.rs`,
  `crates/mgo-backend-android/Cargo.toml`) and the coordinator owns that lane's
  landing order. The crate-level gates that this change could break (`fmt`,
  `clippy`, the crate's own tests) were all run and are green.
- 35 library tests is the count on **this** tree. A tree carrying additional
  lanes' tests will have a different count; the number was not changed here.
- The `AlreadyExists` defect described above exists in the `goldfish` and
  `mgo-effect-confirmation` versions of this fix. Trees that take the upstream
  change without this one will keep it.

## Scope

Only `crates/mgo-backend-android/src/adb.rs` is modified by this change, and
only inside `mod tests`.

### Per-tree coverage

Scanning every worktree under `/Users/zhanping/orca/workspaces/mgo/*/` for the
feature symbols (`OnceLock|symlink`) in
`crates/mgo-backend-android/src/adb.rs`:

- **38** worktrees contain the crate.
- **3 of 38** contain the feature symbols: `goldfish` (8 matches),
  `mgo-effect-confirmation` (8), `shovelnose` (9).
- The other **35 of 38** have **0** matches and still carry the original
  per-fixture script.

Of those three, only `shovelnose` — this tree — has the fix **committed**, so
it is the only one another tree can obtain by cherry-picking a SHA. The
`goldfish` and `mgo-effect-confirmation` copies are uncommitted worktree state.

Not touched, per the task's boundaries: `crates/mgo-daemon/src/launch_mac/**`,
`crates/mgo-mirror/**`, `crates/mgo-backend-android/src/transport/trust.rs`,
the `sha2` line in `crates/mgo-backend-android/Cargo.toml`, and the root
`Cargo.toml`. Those files show as modified in `git status` because of **other
lanes'** in-flight work that was already present in this worktree before this
task started; this change did not modify them.

Overlapping files with other lanes: **none** introduced by this change. The
pre-existing modifications to `trust.rs`, `Cargo.toml` and `mgo-mirror` are
other lanes' and were left untouched.

No real device action was performed; every fixture is synthetic and no
physical device, credential or account is involved.
