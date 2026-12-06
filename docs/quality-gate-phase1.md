# Phase 1 quality gate

The Phase 1 integration tree has the same quality gate as Phase 0, ported from
commit `14e8aa515576ec56b869f790c0e5b23d538f0f1f` and adapted to the Phase 1
workspace. The gate is deliberately fail-closed: a missing metric, a missing
budget, a dirty privacy scan or a missing Phase 1 surface is a stop condition,
not a warning that is ignored.

This document is the Phase 1 source of truth for the gate. It replaces the
Phase 0-only policy documents; the checker must not require those documents
again.

## Running the gate

The machine-wide rule is a **heavy cap of 1**: at most one heavy build/test may
run on the host. Inside that slot the gate uses exactly two workers:

| Variable | Value |
|---|---|
| `CARGO_BUILD_JOBS` | `2` |
| `RUST_TEST_THREADS` | `2` |
| `CMAKE_BUILD_PARALLEL_LEVEL` | `2` |
| `MAKEFLAGS` | `-j2` |

In assignment form the gate exports exactly:

```sh
CARGO_BUILD_JOBS=2
RUST_TEST_THREADS=2
CMAKE_BUILD_PARALLEL_LEVEL=2
MAKEFLAGS=-j2
```

The named recipes let one heavy stage run while the operator holds the
machine-wide slot:

```sh
just preflight       # light: free space + machine resources
just policy          # light: docs + privacy
just check-fast      # light: preflight + policy, no Rust toolchain
just lint            # heavy: cargo fmt + clippy
just test            # heavy: cargo test + ignored tests
just cross-target    # heavy: compile the target-gated crates for other targets
just build-daemon    # heavy: build mgo-daemon, mgo-cli, mgo-mcp
just integration     # heavy: mock-only contract scripts
just check           # full gate, in the Phase 0 order
```

`just check` preserves the Phase 0 recipe order exactly:

1. `scripts/check_disk.py`
2. `scripts/check_resources.py`
3. `cargo fmt --all -- --check`
4. `cargo clippy --workspace --all-targets -- -D warnings`
5. `cargo test --workspace -- --test-threads=2`
6. `cargo test --workspace -- --ignored --test-threads=2`
7. `scripts/check_cross_target.py`
8. `scripts/check_docs.py`
9. `scripts/check_privacy.sh`
10. `cargo build -p mgo-daemon -p mgo-cli -p mgo-mcp`
11. the mock-only integration contracts, in their Phase 0 order.

The binary build stage selects only Phase 1 workspace crates that exist:
`mgo-daemon`, `mgo-cli` and `mgo-mcp`. Workspace-wide lint and test stages use
Cargo's workspace selection, so newly added workspace members are covered
without editing the gate.

## Cross-target compile check

The lint and test stages compile only the host's own target. On the
GitHub-hosted lane that host is `ubuntu-latest`, so every
`cfg(target_os = "windows")` and `cfg(target_os = "macos")` module is left
uncompiled by the whole gate. A broken import, a renamed FFI symbol or a
signature that does not exist on another target therefore passes the lane
green and reaches a merge. That is not hypothetical: the Windows FFI module
merged with `use std::ffi::{c_void, os::raw::c_int}`, and `std::ffi::os` does
not exist, so `cargo check --target x86_64-pc-windows-msvc` failed with
`error[E0433]: cannot find os in ffi` while every lane was green.

`scripts/check_cross_target.py` closes that gap. It runs `cargo check` **and**
`cargo clippy -- -D warnings` for the target-gated crates against a target the
lane never builds, and reports one result per target. A target whose toolchain
is not installed is reported as a **skip**, not as a pass, so the evidence
names what was and was not covered.

The gate covers four targets. Two are desktop: `x86_64-pc-windows-msvc`
(`mgo-backend-windows`) and `x86_64-apple-darwin` (`mgo-backend-macos`). Two are
mobile, and they exist because `mgo-phone-runtime` carries branches the Linux
lane never compiles: `peer_cred.rs` selects `SO_PEERCRED` under
`cfg(target_os = "android")` and `getpeereid` under `cfg(target_os = "ios")`,
and the crate's `cfg(unix)` modules are compiled for neither mobile target on
the hosted runner. The mobile targets are the aarch64 device ABIs the
phone-resident runtime is built for:

| Target triple | Crate | Label | What the target means here |
|---|---|---|---|
| `x86_64-pc-windows-msvc` | `mgo-backend-windows` | windows | Windows desktop backend |
| `x86_64-apple-darwin` | `mgo-backend-macos` | macos | macOS desktop backend |
| `aarch64-apple-ios` | `mgo-phone-runtime` | ios | iOS device (not the simulator) |
| `aarch64-linux-android` | `mgo-phone-runtime` | android | Android arm64 device |

For each target the gate runs exactly:

```sh
cargo check -p <crate> --target <triple>
cargo clippy -p <crate> --all-targets --target <triple> -- -D warnings
```

Both `.github/workflows/check.yml` jobs (`head-check` and `merge-candidate`) and
the `cross-target` stage of `.github/workflows/phase1-evidence.yml` run
`rustup target add` for all four triples before invoking the script, so the
targets are installed rather than skipped. The script prints one
`cross-target-result:` line and one summary-table row per target, so the
evidence lane names all four; a target that is absent is a `SKIP` line, never a
`PASS`. The stage stays fail-closed: any target that fails to compile or lint
fails the script, and the evidence lane's verdict includes
`cross-target:$OUTCOME_CROSS_TARGET`.

Both stages are needed, and the second one was added because running the first
one by hand exposed a class it cannot see. `cargo check` tolerates dead code;
clippy does not. A `cfg`-gated module whose code is unreachable on the foreign
target leaves that code behind as dead code, so a crate can compile for the
foreign target and still be unusable there under `-D warnings`. That was the
real state of the workspace: 15 clippy errors on
`x86_64-pc-windows-msvc`, none of them in the Windows backend, all of them in
the Unix-only paths of the iOS and HarmonyOS crates.

What this stage proves is **compilation and lint cleanliness for another
target**, including the two mobile device targets. It is not a behaviour
observation on that platform. It says nothing about whether the Android
accessibility bridge, the iOS lockdown/usbmux/WDA paths or the kernel peer
credential lookup actually work on a device, and it must never raise a
capability status to `VerifiedOnNamedHost`; only a recorded observation on a
named machine can do that, and that claim belongs in `evidence/`. No foreign
binary is produced or run: `cargo check` and `cargo clippy` need only that
target's standard library, never a linker, an SDK, a device, an emulator or a
simulator.

## Free-space guard

`scripts/check_disk.py` reads the **measured** budget from
`MGO_TASK_BUDGET_MIB`. The value describes the expected peak of build
artifacts plus temporary output for the task that is about to run. The script
reserves **2x** that amount and fails closed below the watermark.

The script never deletes, moves, truncates or otherwise mutates anything. A
missing or invalid budget is an error (exit 2); insufficient free space is a
stop (exit 1).

The GitHub workflow uses a 4096 MiB Phase 1 build-artifact budget, so the disk
preflight requires at least 8192 MiB free on the hosted runner.

## Resource guard

`scripts/check_resources.py` is a revised Phase 1 guard, not a byte-for-byte
copy of the Phase 0 script. Hosted CI must set `MGO_RESOURCE_MODE=ci`; CI
validates the two-worker caps and skips the macOS host-pressure thresholds.
The free-space watermark is enforced for every mode by `scripts/check_disk.py`.

In local mode the guard stops when any of the following holds:

| Control | Phase 1 stop condition |
|---|---|
| Heavy processes | another heavy cargo/build/test is running; the machine-wide **heavy cap of 1** is enforced |
| System-wide memory | free memory is below **25%** |
| Swap growth | swap grew by more than **256 MiB** over at least **five minutes** |
| Free swap | free swap is below **512 MiB** |
| Data volume | free space is below **12 GiB**, or below **2x the remaining build-artifact budget** |
| Orca renderer | the renderer is unresponsive (saturated above 80% of one core) while build fan-out remains |

The retired Phase 0 absolute swap-percentage rule (75 percent of total swap)
is **not** a stop condition. The swap percentage is still reported for
information only, and the report marks it as informational. The retired
memory and Data-volume thresholds are also gone.

One-minute load average is reported as a warning when it is high on two
consecutive checks. It is not a stop condition: on this host it was already
above 22 before any build started, driven by macOS background daemons, and it
did not indicate unsafe memory, disk or swap pressure.

Required local metrics fail closed. A missing renderer metric is optional
evidence, matching the Phase 0 control; it is not converted to zero. Swap
history is kept in `target/mgo-resource-state.json` so the five-minute growth
rule can be evaluated across consecutive preflight runs.

## Privacy guard

`scripts/check_privacy.sh` is strict and light. It scans every git-tracked file
and every untracked, non-ignored file in the working tree. That scope includes
the Phase 1 surfaces explicitly:

- `crates/mgo-daemon/src/phone_api`;
- `crates/mgo-desktop-runtime`;
- the platform backend crates under `crates/mgo-backend-*`;
- `docs/`.

The script fails on private keys, credentials, tokens, API keys, JWTs, tracked
`.env` files, local absolute home-directory paths and raw text reaching a log
or print path in Rust sources.

Unlike Phase 0, the privacy script does **not** invoke Cargo. The Phase 0
script ran `cargo test -p mgo-protocol text_never_persisted`; that is a heavy
Rust command. The Phase 1 script statically checks that the redaction
regression still exists in `crates/mgo-protocol/src/lib.rs`, and the heavy
`just test` stage executes it with the rest of the workspace tests.

## GitHub-hosted evidence

`.github/workflows/check.yml` preserves the two Phase 0 jobs:

- `head-check` checks out `${{ github.event.pull_request.head.sha || github.sha }}`
  and records `checked_sha` in the GitHub step summary;
- `merge-candidate` runs only for pull requests, requires `head-check`, checks
  out `${{ github.sha }}` and records `merge_candidate_sha`.

Both jobs run on `ubuntu-latest` with stable Rust, rustfmt and clippy, set
`MGO_RESOURCE_MODE=ci`, and run the full `just check` gate. This is the source
of the GitHub-hosted compile and test evidence for Phase 1.

## Mock-only integration contracts

All `tests/integration/*.py` scripts use mocks and deterministic fixtures only.
No real device, network service, credential or account is used. The harness
puts marker-writing `adb` and `scrcpy` shims first in `PATH`; a real transport
invocation would write a marker and fail the contract.

| Script | Contract |
|---|---|
| `harness.py` | loopback-only helpers, mock daemon process management and already-built test-binary discovery |
| `daemon_smoke.py` | list devices, mock backend flags, lease acquisition, tap, takeover and late-action rejection |
| `stdio_contract.py` | no TCP bind under `--stdio`, protocol-only stdout, bounded reads and EOF classification |
| `mock_contract.py` | Phase 1 fixtures, loopback JSON-lines/stdio/browser-console transport surface, the transport-free daemon phone API bridge and the shared desktop authority runtime |
| `phone_api_contract.py` | the real `--backend phone` listener: all eight closed phone routes served over a loopback socket, closed-DTO enforcement (unknown field, wrong `api_version`, oversized body), non-loopback bind refusal, the eight MCP phone tools reaching the live daemon, and the five WP1 tools reporting `no WP1 endpoint is served` |
| `desktop_api_contract.py` | the real `--backend desktop` listener: all twelve closed desktop routes served over a loopback socket, closed-DTO enforcement, non-loopback bind refusal, the twelve MCP desktop tools and the twelve `mgo desktop` CLI commands reaching the live listener, and the documented heartbeat and `human_takeover` refusals asserted rather than hidden |
| `cli_contract.py` | daemon-backed commands, session fencing, stdin privacy, concurrent deadlines and transport errors |
| `mcp_contract.py` | MCP JSON-RPC initialize, tools/list, tools/call, fencing and error codes |
| `failure_injection.py` | malformed/oversized/timeout/EOF input, lease expiry, mock failure modes, reconnect and restart fencing |
| `disk_preflight_test.py` | missing/invalid budget and the fail-closed 2x watermark boundary |
| `resource_preflight_test.py` | deterministic coverage of every revised resource stop condition |
| `skill_package_contract.py` | the skill-package checker itself: the real tree passes, while temporary fixtures with a wrong MCP tool name, a default-mode tool name, a wrong CLI command, a wrong CLI flag, a wrong protocol-version pin, a wrong desktop tool/command/daemon flag, and unparseable MCP source are each rejected (or reported as "cannot verify") without cargo or a device |
| `sdk_contract.py` | the external SDK surface: builds and runs the committed out-of-tree example in a temporary directory outside the workspace with a path dependency on `sdk/mgo-sdk`, checks the SDK manifest's versioning policy and public items, and confirms the example is its own workspace that does not reach past the SDK into harness, core or protocol |
| `sdk_phone_socket_contract.py` | the SDK's phone path over a real socket: drives `MgoSdk::phone` against a live `--backend phone` listener through all eight closed phone routes, keeps the pre-transport SDK refusals (`delivery == not_sent`, `retryable == false`) apart from the on-the-wire daemon refusals (`delivery == response_received`), and has no skip path — the out-of-tree driver is rebuilt from the current source and must print its runtime marker |
| `sdk_desktop_socket_contract.py` | the SDK's desktop path over a real socket: drives `MgoSdk::desktop` against a live `--backend desktop` listener through all twelve closed desktop routes, keeps the pre-transport SDK refusals (`delivery == not_sent`, `retryable == false`) apart from the on-the-wire daemon refusals (`delivery == response_received`), asserts the daemon's closed-DTO wire refusals create no authority, asserts the working mock-backend heartbeat renewal and its stale-epoch refusal alongside the `human_takeover` policy refusal, and has no skip path — the out-of-tree driver is rebuilt from the current source and must print its runtime marker |

The transport-free phone API bridge (`crates/mgo-daemon/src/phone_api`) and the
shared desktop authority runtime are library-only surfaces: they deliberately
install no transport. `mock_contract.py` pins their frozen source contracts and
then runs the unit-test binaries that the heavy gate already built for the
`mgo-daemon` crate. It never invokes Cargo. A filter that matches no test is a
failure, so an absent Phase 1 surface cannot silently pass.

The production listener is separate, in
`crates/mgo-daemon/src/phone_api_server.rs`. `phone_api_contract.py` starts the
real `mgo-daemon --backend phone` binary on a free loopback port and proves the
eight closed routes over a socket, enforces the closed DTO and the numeric
loopback bind rule, and drives the MCP `--phase1` surface against the live
daemon. The five WP1 tools are exercised only to prove they report the specific
`no WP1 endpoint is served` reason; no WP1 endpoint exists.

## Light-only validation performed for this port

The port was authored without compiling or running any Rust. The permitted
light checks are:

```sh
MGO_TASK_BUDGET_MIB=6144 python3 scripts/check_disk.py
MGO_TASK_BUDGET_MIB=6144 python3 scripts/check_resources.py
python3 scripts/check_docs.py
bash scripts/check_privacy.sh
python3 -m py_compile scripts/check_disk.py scripts/check_resources.py \
  scripts/check_docs.py tests/integration/*.py
```

The integration scripts that need built binaries were authored but not run in
this light-only job. In particular, nothing compiled and no Rust tests ran.

### Captured results on the landing branch

These are light-check results on the landing branch `zhpigh/phase1-quality-gate`
(base commit `ef04b3c`), **not** compile or test evidence for the combined
desktop and phone tree.

With `MGO_TASK_BUDGET_MIB=6144`:

| Check | Result |
|---|---|
| `python3 -m py_compile scripts/check_disk.py scripts/check_docs.py scripts/check_resources.py tests/integration/*.py` | pass (exit 0) |
| `python3 scripts/check_disk.py` | pass: 180160 MiB free, 12288 MiB required |
| `python3 scripts/check_resources.py` (local) | pass: 0 heavy processes, 41% memory free, 869.44 MiB free swap, 89.39% swap used (informational only), no pause reasons |
| `python3 scripts/check_resources.py` (`MGO_RESOURCE_MODE=ci`) | pass: caps validated, host thresholds skipped |
| `python3 scripts/check_docs.py` | pass |
| `python3 tests/integration/disk_preflight_test.py` | pass |
| `python3 tests/integration/resource_preflight_test.py` | pass |
| `bash scripts/check_privacy.sh` | **blocked**: 58 tracked files with absolute-home-path findings |

The privacy scan covers tracked and untracked, non-ignored files. On the landing
branch every file in the repository is tracked and no tracked file matches
`*.log`, so the finding set is exactly the tracked set. The findings are split
across the top-level directories `crates/` (7 files), `docs/` (49 files) and
`evidence/` (2 files); no file under `scripts/`, `tests/`, `reports/` or
`.github/` has a finding.

The scoped Phase 1 surfaces that exist on this branch were scanned:
`crates/mgo-daemon/src/desktop_runtime` (5 files),
`crates/mgo-backend-android` (2 files) and `docs/` (69 files). The surfaces
that are not on this branch yet are reported as absent by the script:
`crates/mgo-daemon/src/phone_api`, `crates/mgo-backend-macos`,
`crates/mgo-backend-windows`, `crates/mgo-backend-linux` and
`crates/mgo-desktop-host`.

## Known integration blockers

On the landing branch:

- `crates/mgo-daemon/src/phone_api` is not present in the tree, so the phone
  API bridge portion of `mock_contract.py` correctly fails closed until that
  work is integrated;
- the strict privacy scan finds pre-existing local absolute home-directory
  paths in 58 tracked Phase 1 evidence and source files (49 under `docs/`,
  7 under `crates/`, 2 under `evidence/`). The gate is intentionally not
  weakened to hide them; the owning workers must redact or replace those
  paths before the gate can pass. The exact file list is recorded in the
  item 117 landing report.

Both findings are outside the gate port's write scope: the landing job did not
modify `crates/` or unrelated Phase 1 evidence.

## Absent evidence

No Rust binary was built. No Rust test, lint, format or clippy command ran.
`cargo`, `rustc`, `rustfmt`, `clippy`, `npm`, `pnpm`, `yarn`, `make`, and any
build, test, benchmark, GUI, download or device command were not run. The
binary-driven integration scripts remain authored but unrun until the heavy
gate:

- `daemon_smoke.py`;
- `stdio_contract.py`;
- `mock_contract.py`;
- `cli_contract.py`;
- `mcp_contract.py`;
- `failure_injection.py`.

There is no compile, test, runtime, integration or real-device evidence for
the landing commit. GitHub-hosted runners are the compile and test channel.
