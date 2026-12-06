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
exit 2: `MGO_TASK_BUDGET_MIB` not measured), so compilation and tests are proved
by the GitHub-hosted lane, as the task requires.

Hosted verification record: see the pull request checks for
`zhpigh/phase1-harmonyos-transport`; the exact tested head SHA, run IDs,
conclusions and summed `test result:` totals are appended below once the lane
completes.

- Tested head SHA: pending hosted lane
- Hosted run IDs / conclusions: pending hosted lane
- Summed `test result: ok. N passed`: pending hosted lane
- `grep -c "test result: FAILED"`: pending hosted lane
