# HarmonyOS `hdc` transport — implementation evidence (2026-12-06)

## Scope

Item 148: replace the HarmonyOS mock-only device boundary with a real transport
over the platform's own HarmonyOS Device Connector (`hdc`) command line.

| Item | Value |
|---|---|
| Repository | `zhpigh/mgo` |
| Base branch | `zhpigh/phase1-integrated-all` |
| Base commit | `c7bfc4bd1f6d4009489b55e1c3f5541b719f2138` |
| Task branch | `zhpigh/phase1-harmonyos-transport` |
| Transport source | `crates/mgo-backend-harmonyos/src/hdc.rs` |
| Deterministic tests | `crates/mgo-backend-harmonyos/tests/hdc_transport.rs` and the `#[cfg(test)]` module in `hdc.rs` |

## What is now real

`HdcTransport` implements `HarmonyTransport` against documented `hdc` behavior.
Every operation is one or more child processes selected through the injectable
`HdcPathResolver` (`FixedHdcPath` names one binary; `EnvironmentHdcPath` reads
`MGO_HDC_PATH` and otherwise resolves `hdc` from `PATH`).

The exact connector command lines are:

| Operation | Command line |
|---|---|
| Discovery | `hdc list targets -v` |
| TCP connect | `hdc tconn <ip:port>` |
| Connect / permission probe | `hdc -t <connect-key> shell param get const.ohos.apiversion` |
| Permission state | `hdc list targets -v` (reads the documented `Connected` / `Unauthorized` state) |
| Observation | `hdc -t <key> shell snapshot_display -f /data/local/tmp/mgo-observe-<generation>-<sequence>.jpeg` |
| Observation transfer | `hdc -t <key> file recv /data/local/tmp/mgo-observe-<generation>-<sequence>.jpeg <private-temp>/frame.jpeg` |
| Observation cleanup | `hdc -t <key> shell rm -f /data/local/tmp/mgo-observe-<generation>-<sequence>.jpeg` |
| Tap | `hdc -t <key> shell uinput -T -d <x> <y> -u <x> <y>` |
| Swipe | `hdc -t <key> shell uinput -T -m <x1> <y1> <x2> <y2> 500` |
| Text | `hdc -t <key> shell uinput -K -t '<escaped text>'` |
| Key | `hdc -t <key> shell uinput -K -d <code> -u <code>` |
| TCP close | `hdc tconn <ip:port> -remove` |

Input uses the documented `uinput` tool (`-T` touch, `-K` keyboard). Key names
are mapped only to documented OpenHarmony multimodal key codes; a raw decimal
code is also accepted. An unknown name is refused. `cancel_and_confirm`
refuses with `BackendUnavailable`: no documented device-side primitive cancels
input already accepted by `uinput`.

## Process safety

Each child process is:

- bounded by one deadline that covers the whole `observe` / `connect`
  sequence, and is killed when the deadline expires;
- read through bounded stdout and stderr pipes (1 MiB discovery list, 64 KiB
  command output, 64 KiB stderr, 8 MiB observation frame) — never an unbounded
  `read_to_end` on the child stream;
- checked for exit status; a non-zero exit is an error;
- checked for the documented `[Fail]` marker;
- mapped to a specific `HdcError` (`ToolUnavailable`, `TargetMissing`,
  `PermissionRequired`, `Unsupported`, `UnsupportedKey`, `InvalidRequest`,
  `Timeout`, `OutputTooLarge`, `NonZeroExit`, `FailureMarker`,
  `UnparsableOutput`, `Io`) and then to `ControlError`.

Unparsable discovery output, a non-numeric API level, an empty or non-JPEG
capture, an unknown key name, an unsupported transport kind and an oversized
payload are all explicit errors. None is a silent success.

Observation writes the captured JPEG into a private owner-only temporary
directory and removes it on drop; frame bytes are never logged or retained.
The device-side scratch file is removed best-effort.

## What the deterministic tests prove

`tests/hdc_transport.rs` drives the shipping `HdcTransport` against a local
fake connector executable over a real child-process pipe. The fake records its
exact argv. The tests assert:

- the exact argv for discovery, TCP connect, API probe, tap, swipe, text, key,
  observation, transfer, cleanup and TCP close;
- a stable opaque local id that never exposes the connector key;
- `Connected` / `Ready` accepted; `Unauthorized`, `Offline` and an old API
  level refused with distinct errors;
- `request_permission` reads the documented authorization state and never
  grants or changes a device permission;
- timeout enforcement (child killed, `Timeout` returned);
- the output bound (a flooding child is stopped at the bound and reported as
  an error, not a timeout and not a success);
- non-zero exit and `[Fail]` are errors;
- unsupported key names and oversized/NUL text are refused before a child is
  spawned;
- `cancel_and_confirm` returns `BackendUnavailable` without running a child;
- a missing connector binary is `BackendUnavailable`;
- the `uinput` action envelope arrives exactly as sent over the pipe.

## What is not verified

**No HarmonyOS device was connected, and none is expected for this item.** The
transport is implemented, compile-proved and deterministically tested against
a fake connector; it is **not** behaviour-verified on real HarmonyOS hardware.
No L2+ capability is claimed. In particular this evidence does not establish:

- that a real `hdc` build prints exactly the documented `list targets -v`
  columns parsed here;
- that `snapshot_display`, `file recv` and `uinput` behave as documented on a
  named device/API level;
- device authorization, USB/TCP stability, observation latency or frame
  correctness on hardware;
- trusted pairing, accessibility-tree capture, clipboard, or takeover
  cancellation, which remain platform blocked.

The public documentation used as the reference was the Huawei/OpenHarmony
`hdc` guide, the `uinput` guide, the `snapshot_display` screenshot workflow,
the `hdc tconn ... -remove` syntax, and the `@ohos.multimodalInput.keyCode`
table. No third-party source was copied, translated or adapted.

## Commands and hosted verification

Local resource preflight refused a local Cargo build (`scripts/check_resources.py`
exit 2: `MGO_TASK_BUDGET_MIB` not measured), so compilation and tests were
proved by the GitHub-hosted lanes, as the task requires.

Toolchain observed on the hosted runner:

- `rustc 1.100.1 (20ddd0171 2026-11-25)`
- `cargo 1.100.1 (3acc79c0c 2026-11-05)`
- `CARGO_BUILD_JOBS=2`, `RUST_TEST_THREADS=2`, `CMAKE_BUILD_PARALLEL_LEVEL=2`,
  `MAKEFLAGS=-j2`, `MGO_RESOURCE_MODE=ci`, `MGO_TASK_BUDGET_MIB=2048`

Tested code head SHA: `d7aa7233a96f76124ff169ed68f269c9f6521f29`

Hosted runs for that SHA (all green):

| Workflow | Run ID | Event | Conclusion |
|---|---|---|---|
| phase1-evidence | `47663154989` | push | success |
| exact-head-and-merge-candidate (head-check) | `47663154982` | push | success |
| exact-head-and-merge-candidate (head-check + merge-candidate) | `47663159920` | pull_request | success |

Outcomes from the phase1-evidence log:

- Summed `test result: ok. N passed` across the `test` step: **510** (the
  `ignored-tests` step contributed 0).
- `grep -c "test result: FAILED"`: **0**.
- The new `tests/hdc_transport.rs` target: **18 passed, 0 failed**.
- `cargo fmt --all -- --check`: pass.
- `cargo clippy --workspace --all-targets -- -D warnings`: pass.
- `cargo build -p mgo-daemon -p mgo-cli -p mgo-mcp`: pass.
- Policy: `check_docs.py`, `check_skill_package.py`, `check_source_drop.py`,
  `check_privacy.sh` all PASS.

Integration contract scripts, each reported PASS in run `47663154989`:

```
integration-result: PASS harness.py
integration-result: PASS daemon_smoke.py
integration-result: PASS stdio_contract.py
integration-result: PASS mock_contract.py
integration-result: PASS cli_contract.py
integration-result: PASS mcp_contract.py
integration-result: PASS failure_injection.py
integration-result: PASS disk_preflight_test.py
integration-result: PASS resource_preflight_test.py
integration-result: PASS skill_package_contract.py
integration-result: PASS source_drop_contract.py
```

The only commit after `d7aa723` is this evidence file, which changes no source
or test. The same two workflows are re-run on that final PR head; the pull
request records their run IDs.

## Limitations restated

Compile-proved and deterministically tested against a fake connector is not
host verification. No HarmonyOS hardware exists for this project, so the
capability matrix intentionally stops at
`TransportImplementedNotRealDeviceVerified`. It must not be raised to
`HostVerified` without a named device and a recorded observation.
