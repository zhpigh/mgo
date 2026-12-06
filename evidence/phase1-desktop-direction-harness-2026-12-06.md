# Phase 1 desktop-direction harness evidence (2026-12-06)

## Scope and exact revisions

- Repository: <https://github.com/zhpigh/mgo>
- Branch: `zhpigh/desktop-direction-phase1`
- Base: `origin/master` at `801d1f6` (rebased onto the current master)
- Code revision: `3ed1851` (desktop harness change), on top of `801d1f6`
- Worktree: the assigned Orca worktree (absolute home path omitted)
- Toolchain: `rustc 1.98.0 (88d9e12ae 2026-08-18)`, `cargo 1.98.0
  (797e8a9bc 2026-08-05)`, `just 1.59.0`
- Host: macOS (Darwin 24.6.0, arm64)

## What this change adds

The desktop direction (Direction A) already had native macOS, Windows and Linux
transports and one `DesktopAuthorityRuntime`, but no AI-harness surface could
reach it. This change adds that surface without changing the phone surface or
the honesty boundary.

1. **`mgo-desktop-runtime` crate.** The `desktop_runtime` module is moved
   (`git mv`) from `mgo-daemon` into a new workspace member with the same
   public API. The relocated `tests.rs` is byte-identical; the relocation is a
   pure move. The three platform backends and `mgo-desktop-host` now take a
   path dependency on the new crate, and `mgo-daemon` re-exports the module at
   its old path (`mgo_daemon::desktop_runtime`) so the integration tests and
   the direction-D tests keep compiling unchanged. The root
   `Cargo.toml [workspace.dependencies]` table is untouched; only the
   `[workspace] members` list gained the new crate.
2. **Daemon-local desktop API.** Closed `op`/`api_version` request DTOs
   (`deny_unknown_fields`), one `DesktopApiDispatcher` over the single
   `DesktopAuthorityRuntime`, and a loopback-only JSON-lines listener. The
   daemon owns wall and monotonic clocks, derives the target-action envelope
   and hashes, and owns the idempotency key scope. The API keeps no claim,
   session, lease, fence, idempotency, audit or human state of its own.
3. **Explicit daemon backend selection.** `--backend desktop` with
   `--desktop-platform macos|windows|linux`, `--desktop-mode mock|native`,
   `--desktop-store memory|unavailable` and `--desktop-api <loopback>`. Desktop
   mode starts no phone controller and rejects `--stdio`, `--http`, a
   positional phone address, `--adb-path` and the mock phone options.
4. **Harness surfaces.** Twelve `mgo_desktop_*` MCP tools behind
   `mgo-mcp --desktop`, twelve `mgo desktop` CLI commands, and the loopback-only
   `MGO_DESKTOP_API_ADDR` transport. The phone `mgo_phase1_*` tools, `mgo
   phase1` commands and `MGO_PHONE_API_ADDR` are unchanged. The two directions
   have separate listeners, request envelopes, tool namespaces and transports;
   neither falls back to the other.
5. **Explicit refusals.** Desktop human takeover returns
   `human_action_not_authorized` with reason
   `desktop_human_takeover_not_available` and `retryable: false`; it is never a
   generic malformed-request error. `fence` accepts only
   `trigger=emergency_fence`; every other trigger is refused per trigger with
   `permission_denied` and `desktop_fence_trigger_<trigger>_not_available`. The
   refusal is recorded in the API refusal log, not as an authority audit fence
   event. Refusal records carry no actor, credential or action text.
6. **Honesty at runtime.** The `capabilities` outcome states, in the daemon's
   own response:
   - the authority store is in-memory and non-durable, and a restart loses
     claim, lease, fence and idempotency state;
   - there is no desktop human credential in Phase 1 and
     `human_takeover_over_api` is `false`;
   - accessibility-tree observation is not implemented and `ui_reference` is
     refused with `unsupported_capability`;
   - screen capture is not implemented and no frame or free-text content is
     persisted;
   - connected-computer (Direction D) authority is not reachable.

   The capability rows are derived from the existing authoritative matrix; the
   API adds no status and no new named-host claim.

## Deterministic regressions

All tests are deterministic and use synthetic fixtures (mock store, manual or
system clock, recording backend). No device, emulator, simulator, credential or
account was contacted.

- `mgo-desktop-runtime` (29): the 20 relocated runtime tests unchanged, plus 9
  API tests covering connect/activate/submit through one runtime, two
  dispatchers sharing one runtime, fence and direct human takeover making an
  old submit stale, the explicit takeover refusal and its refusal record,
  per-trigger fence refusals, caller-clock/phone-field rejection before
  dispatch, capability limitations, actor-scoped audit summary, and a second
  fence being stale.
- `mgo-desktop-host` (5): two new tests prove every platform's API description
  is honest (in-memory store, no human credential, no AX/capture, blocked rows
  fail closed, only macOS carries named-host rows) and that the API dispatcher
  and host share one runtime (`Arc::ptr_eq`) and dispatch one action through
  it.
- `mgo-harness` (11): four new desktop tests plus the existing seven. They
  prove the desktop and phone tool namespaces are disjoint, caller clocks and
  phone fields are rejected before transport I/O, a phone-only client cannot
  reach a desktop route, a desktop transport cannot reach the phone protocol,
  version/timeout are checked before I/O, a daemon refusal keeps its reason and
  `response_received` delivery, a wrong-route outcome is rejected, and the
  inventory never claims a host or capability.
- `mgo-mcp` (12): four new desktop tests prove the two-phase initialize
  handshake, twelve closed tool schemas, fail-closed behaviour with no
  transport, the explicit takeover refusal with no retry, and that phone tools
  and a leaked `device_id` are not accepted by the desktop dispatcher.
- `mgo-cli` (13): seven new desktop tests prove the command list matches the
  route list, phone commands are not accepted, named/nested-JSON parsing and
  metadata, unknown phone flags and positionals are rejected per route, fence
  accepts only its declared fields, later values win, and numeric fields reject
  non-integers.
- `mgo-daemon` binary (11): six new tests prove `--backend desktop` parses,
  desktop defaults are host OS/mock/memory, every phone and mock option is
  rejected in desktop mode, the phone TCP listener is never kept, and the
  desktop API address must be numeric loopback.

## Commands and outcomes

The machine-wide heavy-slot guard passed before the local heavy commands:
`MGO_TASK_BUDGET_MIB=2048 python3 scripts/check_resources.py` reported
`"ok": true`, `active_heavy_count: 0`. Heavy commands ran with
`CARGO_BUILD_JOBS=2` and `--test-threads=2`.

| Command | Outcome |
| --- | --- |
| `cargo fmt --all -- --check` | pass |
| `CARGO_BUILD_JOBS=2 cargo clippy --workspace --all-targets -- -D warnings` | pass |
| `CARGO_BUILD_JOBS=2 cargo test --workspace --no-fail-fast -- --test-threads=2` | 58 result lines, 660 passed, 0 failed, 2 ignored |
| `MGO_TASK_BUDGET_MIB=2048 just check-fast` | pass (disk, resources, docs, skill package, source drop, privacy) |
| `CARGO_BUILD_JOBS=2 python3 scripts/check_cross_target.py` | pass (Windows and macOS target-gated crates compile and are lint clean) |
| `python3 scripts/check_skill_package.py` | pass: 14 phone tools, 12 desktop tools, 12 legacy tools, 14 phone commands, 12 desktop commands, 46 CLI flags |
| `python3 tests/integration/mock_contract.py` | pass: 8 fixtures, 20 phone API tests, 19 relocated desktop runtime tests |
| `python3 tests/integration/skill_package_contract.py` | pass: real tree verified; phone and desktop tool/command/flag/version drift and unparseable source all rejected |

The hosted `exact-head-and-merge-candidate` workflow remains the compile/test
channel of record. On head `5bf5c62` (the rebased code line plus its evidence
and integration fixes, before this file was updated), push run
<https://github.com/zhpigh/mgo/actions/runs/47673741859> passed:

- 116 per-target `test result:` lines, **662 passed / 0 failed / 2 ignored**;
- `grep -c "test result: FAILED"` = **0**;
- four `cross-target-result: PASS` lines (windows, macos, ios, android).

The final head adds only this evidence update, so its lane is expected to match.
The lane numbers for the final head are reported on the draft PR and in the task
report.

## Honesty boundary and limitations

- No new platform row claims a named host. The only `verified_on_named_host`
  rows remain the macOS rows recorded in
  `evidence/phase1-macos-native-transport.md`; the new host test asserts that
  Windows and Linux never carry that status.
- The desktop authority store is **in-memory and non-durable**. A daemon
  restart loses claim, session, lease, fence and idempotency state.
- There is **no desktop human credential** in Phase 1, and human takeover over
  the desktop API is always refused.
- Accessibility-tree observation and `ui_reference` are **not implemented**;
  screen capture is **not implemented** and no frame or free-text content is
  persisted.
- Native desktop mode is unverified. It fails closed when the platform gate is
  missing; the deterministic tests use the mock backend.
- iPhone and HarmonyOS remain unverified. No L2+ claim is made for any device.
- The desktop listener has no caller authentication. It is loopback-only and
  non-production; an authorized daemon transport must be configured explicitly.
- No permission was requested, prompted for or modified on any platform; no
  elevation or secure-desktop access was attempted; no desktop coordinates or
  host pointer/keyboard API was used for device control.
