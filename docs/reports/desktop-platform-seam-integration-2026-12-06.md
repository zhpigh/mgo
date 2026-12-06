# Item 116 — desktop platform seam integration report

Date: 2026-12-06
Workspace: `/Users/zhanping/orca/workspaces/mgo/phase1-integration-frozen-wp1`
Branch: `zhpigh/phase1-integration-frozen-wp1`
Task: `task_53cafe549860`
Dispatch: `ctx_4b7ef2c01e77`
Worker session: `orca_session_id:356c3dcd-a253-43f0-8092-af6bbc290ec4`
Frozen baseline tree: `e526ac3a227ac710c47093f28547139b37b05a07`
(item 109 seam source, shared with this job)

> **Landing note (item 122, 2026-12-06).** This report was authored in the item
> 116 workspace named above and was landed on `zhpigh/phase1-desktop-platform`
> in `ef3c8fcd10a56edde659c43f9d9417c1f1191c43`, followed by this
> documentation-only reference correction. The landing copied the four crates
> and the two documents, ran `cargo fmt --all` and `cargo fmt --all -- --check`,
> and left the landed tree rustfmt-clean; no `cargo build`, `cargo check`,
> `cargo test` or `cargo clippy` was run. Item 122 changed documentation only.
> The item 109 daemon seam edits described in section 2 were **not** landed:
> the committed daemon still calls the non-existent `DispatchReceipt::validate`
> at `crates/mgo-daemon/src/desktop_runtime/runtime.rs:807` and
> `crates/mgo-daemon/src/desktop_runtime/mock_store.rs:831`, and fixing those
> calls is item 121's responsibility. The hand-edited `Cargo.lock` described in
> section 1.5 was also **not** landed; the committed `Cargo.lock` remains
> unchanged at `b27cf58`. File:line references below point at the landed
> rustfmt-clean files, except the two section 2 defect sites, which intentionally
> identify the item 116 authoring state.

## Disposition

The macOS, Windows and Linux desktop backends are bound to the shared item 109
target-general desktop authority/runtime seam. The three platforms now share
**one** desktop authority — one claim, one session, one lease, one fence
ladder, one idempotency ledger, one audit trail and one human-takeover state
machine — instead of three.

**Nothing was compiled and nothing was executed.** Item 116 authoring ran no
build, test or formatting tool. The source landing ran `cargo fmt --all` and
`cargo fmt --all -- --check`, and the landed tree is rustfmt-clean; no
`cargo build`, `cargo check`, `cargo test`, `cargo clippy`, `just`, `npm`, `pnpm`,
`yarn` or `make` was run. No test binary was built or executed, no daemon was
started, no native platform API was called, no GUI automation was performed,
and no real device was touched. Every regression named in this report is an
**authored test**, not a passing-test result. The report is source-level
evidence only.

The authoritative native surface for all three platforms is a **fail-closed
scaffold**: it contains no native platform call and never simulates,
auto-grants or bypasses a platform permission. Every platform capability that
is not blocked is reported as `NotRealDeviceVerified`, not as working.

## 1. Files added

### 1.1 `crates/mgo-backend-macos` — macOS backend

| File | Lines | Contents |
|---|---|---|
| `crates/mgo-backend-macos/Cargo.toml` | 11 | Crate manifest; depends on `mgo-core` + `mgo-daemon` only. |
| `crates/mgo-backend-macos/src/lib.rs` | 30 | Module wiring and re-exports. |
| `crates/mgo-backend-macos/src/capability.rs` | 224 | TCC permission vocabulary (`:15-48`), status enum (`:87-100`), row type (`:102-117`), 10-row matrix (`:125-219`), `capability_matrix()` (`:221-224`). |
| `crates/mgo-backend-macos/src/port.rs` | 105 | `MacOsAction` (`:13-22`), `MacOsBackendError` (`:26-43`), `is_known_no_effect` (`:51-63`), `error_code` (`:65-77`), `MacOsDesktopPort` trait (`:85-105`). |
| `crates/mgo-backend-macos/src/adapter.rs` | 197 | `MacOsDesktopInputAdapter` (`:25-38`), action translation (`:44-61`), `dispatched` result (`:72-108`), `not_dispatched` result (`:111-148`), `DesktopInputAdapter` impl (`:151-197`). |
| `crates/mgo-backend-macos/src/mock.rs` | 250 | `MockMacOsBackend` (`:37-50`), `granted_session()` (`:91-97`), permission mutators (`:106-137`), `required_permissions` (`:157-167`), bounds check (`:169-181`), `execute` (`:189-234`), `cancel_and_confirm` (`:236-240`), `permission_state` (`:242-249`). |
| `crates/mgo-backend-macos/src/native.rs` | 41 | `NativeMacOsBackend` — refuses every action (`:30-32`) and every cancellation (`:34-36`), reports `NotDetermined` for every permission (`:38-40`). |
| `crates/mgo-backend-macos/src/tests.rs` | 383 | 5 authored regressions (`:215-383`). |

### 1.2 `crates/mgo-backend-windows` — Windows backend

| File | Lines | Contents |
|---|---|---|
| `crates/mgo-backend-windows/Cargo.toml` | 11 | Crate manifest; depends on `mgo-core` + `mgo-daemon` only. |
| `crates/mgo-backend-windows/src/lib.rs` | 31 | Module wiring and re-exports. |
| `crates/mgo-backend-windows/src/capability.rs` | 215 | `WindowsPermission` (`:12-24`), API families (`:45-53`), status enum (`:90-101`), row type (`:104-119`), 9-row matrix (`:126-210`), `capability_matrix()` (`:212-215`). |
| `crates/mgo-backend-windows/src/port.rs` | 113 | `WindowsAction` (`:13-22`), `WindowsBackendError` incl. `IntegrityLevelBlocked` (`:26-49`), `is_known_no_effect` (`:57-70`), `error_code` (`:72-85`), `WindowsDesktopPort` trait (`:93-113`). |
| `crates/mgo-backend-windows/src/adapter.rs` | 197 | Same shape as the macOS adapter; `Tap`→`Click`, `Swipe`→`Drag`, `UiReference`→`UnsupportedCapability` (`:59`). |
| `crates/mgo-backend-windows/src/mock.rs` | 270 | `MockWindowsBackend` (`:37-51`), `granted_session()` (`:97-103`), `set_secure_desktop` (`:131-134`), `required_permissions` (`:172-182`), `execute` with the secure-desktop refusal (`:204-254`), `cancel_and_confirm` (`:256-260`). |
| `crates/mgo-backend-windows/src/native.rs` | 41 | `NativeWindowsBackend` — refuses every action (`:30-32`) and cancellation (`:34-36`); reports `NotDetermined` (`:38-40`). |
| `crates/mgo-backend-windows/src/tests.rs` | 405 | 6 authored regressions (`:217-405`). |

### 1.3 `crates/mgo-backend-linux` — Linux backend

| File | Lines | Contents |
|---|---|---|
| `crates/mgo-backend-linux/Cargo.toml` | 11 | Crate manifest; depends on `mgo-core` + `mgo-daemon` only. |
| `crates/mgo-backend-linux/src/lib.rs` | 31 | Module wiring and re-exports. |
| `crates/mgo-backend-linux/src/capability.rs` | 273 | `LinuxDisplayServer` (`:21-41`), `LinuxPermission` (`:51-64`), API families (`:87-96`), status enum (`:133-145`), row type with the extra `display_servers` field (`:147-164`), 9-row matrix (`:171-268`), `capability_matrix()` (`:270-273`). |
| `crates/mgo-backend-linux/src/port.rs` | 107 | `LinuxAction` (`:13-22`), `LinuxBackendError` (`:26-45`), `is_known_no_effect` (`:53-65`), `error_code` (`:67-79`), `LinuxDesktopPort` trait (`:87-107`). |
| `crates/mgo-backend-linux/src/adapter.rs` | 197 | Same shape as the other two adapters. |
| `crates/mgo-backend-linux/src/mock.rs` | 288 | `MockLinuxBackend` (`:39-53`), `granted_session()` (`:103-110`), `granted_wayland_session()` (`:115-122`), `display_server` accessors (`:125-134`), `execute` with the Wayland refusal (`:221-272`), `cancel_and_confirm` (`:274-278`). |
| `crates/mgo-backend-linux/src/native.rs` | 41 | `NativeLinuxBackend` — refuses every action (`:30-32`) and cancellation (`:34-36`); reports `NotDetermined` (`:38-40`). |
| `crates/mgo-backend-linux/src/tests.rs` | 417 | 6 authored regressions (`:218-417`). |

### 1.4 `crates/mgo-desktop-host` — the single composition point

| File | Lines | Contents |
|---|---|---|
| `crates/mgo-desktop-host/Cargo.toml` | 14 | Depends on `mgo-core`, `mgo-daemon` and the three platform crates. |
| `crates/mgo-desktop-host/src/lib.rs` | 349 | `DesktopPlatform` (`:32-54`), `DesktopBackendMode` (`:57-64`), `MockDesktopBackend` (`:68-95`), `HostCapabilityStatus` (`:98-110`), `HostCapabilityRow` (`:113-130`), `DesktopHost::new` — the **single** runtime construction site (`:146-204`, runtime built at `:197`), `capability_rows()` (`:231-295`), `blocked_capabilities()` (`:302-307`), `HostStatus` bridge (`:316-349`). |
| `crates/mgo-desktop-host/src/tests.rs` | 462 | 3 authored regressions (`:236-462`). |

### 1.5 Workspace and documentation files modified or added

| File | Change |
|---|---|
| `Cargo.toml` | Added members `crates/mgo-backend-macos`, `crates/mgo-backend-windows`, `crates/mgo-backend-linux`, `crates/mgo-desktop-host` (`:8-11`) and the matching `[workspace.dependencies]` path entries (`:36-39`). |
| `Cargo.lock` | **Item 116 authoring state; not landed.** Item 116 hand-edited the lock file to add the four new workspace packages (`mgo-backend-linux` `:86-92`, `mgo-backend-macos` `:94-100`, `mgo-backend-windows` `:102-108`, `mgo-desktop-host` `:158-166`). **That lock file was hand-edited and is unverified**: cargo was not run, so it was not regenerated, resolved or validated. The landing did not carry it over: the committed `Cargo.lock` is unchanged at `b27cf58` and still does not list the four new packages. Cargo regenerates it from the manifests on the runner. |
| `docs/desktop-platform-capability-matrix-2026-12-06.md` | New — the combined three-section capability matrix. |
| `docs/reports/desktop-platform-seam-integration-2026-12-06.md` | New — this report. |

## 2. Files modified (item 109 seam — two genuine defect fixes only)

Item 109's `crates/mgo-daemon/src/desktop_runtime/` is **untracked in the working
tree** (`git status` reports `?? crates/mgo-daemon/src/desktop_runtime/`), so
the two edits below are the only changes made to that directory. No item 109
file was reverted, rewritten or weakened.

> **Landing status.** These two edits were **not** landed. The source landing
> deliberately left `crates/mgo-daemon` untouched, so the committed daemon
> still contains the two invalid calls described below; fixing them is item
> 121's responsibility. The file:line references in this section identify the
> item 116 authoring workspace, not the landed tree.

### 2.1 `crates/mgo-daemon/src/desktop_runtime/runtime.rs:807-810`

**Defect.** The item 109 adapter-result validation called
`receipt.validate()?` on a `mgo_core::phase1::action::DispatchReceipt`.
The frozen `crates/mgo-core/src/phase1/action.rs:347-383` exposes exactly two
methods on `DispatchReceipt`: the constructor-free struct and
`validate_against_result(&self, result) -> Result<(), ContractError>`. There is
**no** `DispatchReceipt::validate`. The call therefore does not resolve against
the frozen contract.

**Fix.** The invalid call was deleted and replaced by the cross-check that the
frozen type actually provides:

```rust
// `DispatchReceipt` exposes `validate_against_result` only; the receipt
// and result consistency is enforced by the cross-check below.
result.validate()?;
validate_receipt_against_target_result(receipt, result)?;
```

**Why this is not a weakening.** `validate_receipt_against_target_result` is
the daemon-side helper that performs the same receipt↔result consistency
check (`crates/mgo-daemon/src/desktop_runtime/runtime.rs:32` imports it). The
adjacent `result.validate()?` still validates the target result against the
frozen result table. The deleted call was not a redundant second check — it
was a call to a method that does not exist, so it could never have run.

### 2.2 `crates/mgo-daemon/src/desktop_runtime/mock_store.rs:831-835`

**Defect.** The item 109 store `commit` path called
`request.receipt.validate()?` — the same non-existent method.

**Fix.** Same change: the call was deleted, leaving the already-present
`request.result.validate()?` (`:833`) and
`validate_receipt_against_target_result(&request.receipt, &request.result)?`
(`:835`).

**Note on a nearby call that was deliberately NOT changed.**
`crates/mgo-daemon/src/desktop_runtime/mock_store.rs:1212` calls
`receipt.validate(&state.config)?` on a `DesktopActivationReceipt`, a
different type that genuinely declares `validate(&self, config: &DesktopAuthorityConfig)`
at `crates/mgo-daemon/src/desktop_runtime/model.rs:288`. That call is correct
and was left untouched.

## 3. Deterministic regressions authored

All regressions reuse the item 109 `MockDesktopAuthorityStore`
(`crates/mgo-daemon/src/desktop_runtime/mock_store.rs:34-44`) and the item 109
`DesktopAuthorityRuntime`. Nothing was duplicated: the platform crates own no
store, no clock, no audit sink and no runtime of their own.

### 3.1 macOS — `crates/mgo-backend-macos/src/tests.rs`

| Test | Line | What it asserts |
|---|---|---|
| `mock_end_to_end_control_dispatch_uses_the_shared_authority` | 216 | A grant → connect → activate → reserve → dispatch cycle produces exactly one mock host event and a terminal `Completed` result through the shared authority. |
| `denied_tcc_permission_fails_closed_without_a_host_event` | 249 | With a TCC permission denied, the adapter commits a `NotAccepted` receipt with `Failed` / `FailedNoEffect` / `was_dispatched == False` and **zero** mock host events. |
| `ambiguous_transport_failure_recovers_without_a_second_dispatch` | 267 | A transport failure surfaces as `ErrorCode::OutcomeUnknown`, the runtime enters `BackendUncertain`, recovery fences the session, cancels the adapter exactly once, retains the unknown operation and never produces a second host event. |
| `capability_matrix_distinguishes_implemented_blocked_and_unverified` | 317 | The matrix contains an `Implemented` row, a `Blocked` row and a `NotRealDeviceVerified` row, and every blocked row fails closed. |
| `native_scaffold_fails_closed_for_every_action` | 363 | The native scaffold refuses every action and every cancellation. |

### 3.2 Windows — `crates/mgo-backend-windows/src/tests.rs`

| Test | Line | What it asserts |
|---|---|---|
| `mock_end_to_end_control_dispatch_uses_the_shared_authority` | 218 | Same end-to-end control cycle on the Windows surface. |
| `denied_windows_gate_fails_closed_without_a_host_event` | 251 | A denied Windows gate fails closed with zero host events. |
| `secure_desktop_input_fails_closed_without_elevation` | 269 | The secure-desktop refusal produces `PermissionDenied` and zero host events; the backend never elevates. |
| `ambiguous_transport_failure_recovers_without_a_second_dispatch` | 289 | Same recovery contract on the Windows surface. |
| `capability_matrix_distinguishes_implemented_blocked_and_unverified` | 339 | Same three-way status distinction. |
| `native_scaffold_fails_closed_for_every_action` | 385 | Same native refusal. |

### 3.3 Linux — `crates/mgo-backend-linux/src/tests.rs`

| Test | Line | What it asserts |
|---|---|---|
| `mock_end_to_end_control_dispatch_uses_the_shared_authority` | 219 | Same end-to-end control cycle on the Linux surface (X11). |
| `denied_x11_authorization_fails_closed_without_a_host_event` | 252 | A denied X11 authorization fails closed with zero host events. |
| `wayland_session_fails_closed_for_every_input` | 270 | On a Wayland session every input is refused with `PlatformBlocked` and zero host events; no mirror-window route exists. |
| `ambiguous_transport_failure_recovers_without_a_second_dispatch` | 293 | Same recovery contract on the Linux surface. |
| `capability_matrix_distinguishes_implemented_blocked_and_unverified` | 343 | Same three-way status distinction. |
| `native_scaffold_fails_closed_for_every_action` | 397 | Same native refusal. |

### 3.4 Cross-platform — `crates/mgo-desktop-host/src/tests.rs`

| Test | Line | What it asserts |
|---|---|---|
| `one_desktop_authority_per_lineage_is_shared_by_every_platform` | 237 | The core "one authority" proof. A Linux host connects and activates; a macOS host on the same lineage and the same store is refused with `ErrorCode::OwnershipUncertain`; the store still holds exactly one claim and one live session; the owner's dispatch reaches only the owner's mock (1 event) and not the refused platform's mock (0 events); after the owner fences with `FenceTrigger::EmergencyFence`, a fresh Windows host takes the lineage over (transport generation 3, claim epoch 2, fence epoch 3) and there is still exactly one claim and one live session; the fenced platform's dispatch now fails with `ErrorCode::StaleSession` and produces no further host event. |
| `every_platform_reports_the_same_capability_vocabulary` | 357 | All three platforms expose the same `Implemented` / `Blocked` / `NotRealDeviceVerified` vocabulary; every blocked row fails closed; on the native surface no row is claimed as `Implemented`; the native host has no mock handle. |
| `native_host_fails_closed_for_every_input` | 396 | On each platform the native host refuses every input. Each platform uses its own lineage so the assertion is about the platform boundary and not about transport generations. |

## 4. How "exactly one desktop authority" is enforced

* `crates/mgo-daemon` does **not** depend on any platform crate
  (`crates/mgo-daemon/Cargo.toml` lists `mgo-core`, `mgo-protocol`,
  `mgo-backend-android`, `serde`, `serde_json` only). There is no cycle and no
  platform-side entry point into the daemon.
* The platform crates depend on `mgo-daemon` only for the seam trait
  (`crates/mgo-daemon/src/desktop_runtime/model.rs:992-1013`); they own no
  `DeviceId`, claim, epoch, lease, fence, idempotency key, audit record or
  peer identity. This is stated in each crate's `port.rs` contract
  (`macos:80-84`, `windows:88-92`, `linux:82-86`) and in each `lib.rs` header.
* `crates/mgo-desktop-host/src/lib.rs:197` is the **only** site that constructs
  a `DesktopAuthorityRuntime`, and it installs exactly one adapter into it:

  ```rust
  let runtime = DesktopAuthorityRuntime::new(store, audit, clock)?.with_adapter(adapter);
  ```

  The `adapter` is built by the `match` at `:153-196`, one branch per platform,
  each producing exactly one adapter instance.
* The shared store keeps one claim per lineage, so a second platform host
  cannot fork the authority; it is refused with `ErrorCode::OwnershipUncertain`
  (asserted at `crates/mgo-desktop-host/src/tests.rs:256-258`).

## 5. Frozen-contract comparison

Command run (read-only `git`):

```
git -C /Users/zhanping/orca/workspaces/mgo/phase1-integration-frozen-wp1 diff --name-only e526ac3a227ac710c47093f28547139b37b05a07 -- crates/mgo-core crates/mgo-protocol
```

Output: **empty** (no output lines).

A second form was also run to catch additions and removals rather than only
content changes:

```
git diff --name-status e526ac3a227ac710c47093f28547139b37b05a07 -- crates/mgo-core crates/mgo-protocol
```

Output: **empty**, and the line count was `0`.

Result: `crates/mgo-core` and `crates/mgo-protocol` are byte-identical to the
baseline tree `e526ac3a227ac710c47093f28547139b37b05a07`. No file was added,
removed or modified under either directory. The baseline ref
`refs/mgo/baselines/phase1-2026-12-06` was not touched.

The source landing re-ran the same check in the landed tree, after staging:

```
git add -A
git diff --name-only e526ac3a227ac710c47093f28547139b37b05a07 -- crates/mgo-core crates/mgo-protocol
```

Output: **empty** (no output lines). The frozen contracts are byte-identical
after the landing commit as well.

## 6. Blocked permissions and blocked capabilities

"Blocked" means: cannot be implemented honestly at the declared platform
boundary. Both the mock and the native surface refuse it. No permission is
simulated, auto-granted or bypassed anywhere in this change.

### 6.1 macOS

| Blocked capability | Gating permission | Refusal path |
|---|---|---|
| `clipboard_read` | `macos.tcc.accessibility` (named, but no clipboard path is implemented) | Always refused; not emulated through the input path (`crates/mgo-backend-macos/src/capability.rs:191-198`). |

### 6.2 Windows

| Blocked capability | Gating permission | Refusal path |
|---|---|---|
| `elevated_or_secure_desktop_input` | `windows.integrity_level` (UIPI/UAC); the secure desktop is unreachable for every process | `IntegrityLevelBlocked` → `ErrorCode::PermissionDenied` (`crates/mgo-backend-windows/src/mock.rs:212-216`, `crates/mgo-backend-windows/src/port.rs:42-46,72-85`). The backend never elevates. |
| `clipboard` | none implemented | Always refused (`crates/mgo-backend-windows/src/capability.rs:181-188`). |

### 6.3 Linux

| Blocked capability | Gating permission | Refusal path |
|---|---|---|
| `wayland_input_injection` | No sanctioned general input-injection protocol exists on Wayland; there is no permission that unlocks it | `PlatformBlocked` → `ErrorCode::UnsupportedCapability` (`crates/mgo-backend-linux/src/mock.rs:229-234`, `crates/mgo-backend-linux/src/capability.rs:226-234`). The backend never routes input through a mirror window or a private protocol extension. |
| `clipboard` | none implemented | Always refused (`crates/mgo-backend-linux/src/capability.rs:235-243`). |

### 6.4 Full blocked-permission name list

* `macos.tcc.accessibility` — blocked **only** for `clipboard_read`. It remains
  available for the AX/pointer/keyboard/text capabilities.
* `windows.integrity_level` — blocked **only** for
  `elevated_or_secure_desktop_input`. It remains available for the ordinary
  input path.
* Linux: `linux.wayland` input injection is blocked at the protocol level, so
  there is **no** permission name that unlocks it. `linux.x11_authorization`
  and `linux.x11_input_injection` remain available on X11 only.
* Clipboard on all three platforms: no permission is implemented, so no
  permission name appears.

## 7. Missing production components

These are the production pieces that this job does **not** deliver. They are
listed so the item is not over-claimed.

1. **Durable store.** `MockDesktopAuthorityStore` holds the whole authority
   snapshot in a `std::sync::Mutex<Option<DesktopAuthoritySnapshot>>`
   (`crates/mgo-daemon/src/desktop_runtime/mock_store.rs:34-44`). It is
   in-process and in-memory: it does not survive a restart, it is not shared
   between processes, and it has no crash-consistent write path. A production
   desktop authority needs a durable, fsync-ordered ledger for the claim,
   session, lease, fence and idempotency records.
2. **Authenticated remote-principal mapping.** Nothing in this tree maps a
   remote principal onto an authenticated local desktop identity. The shared
   runtime carries an `ActorIdentity` through the envelope, but the mapping
   from "who is asking on the other end" to "which local desktop principal
   may be claimed" is not implemented here.
3. **Canonical-owner proof.** The store keeps one claim per lineage, and a
   second platform host is refused with `OwnershipUncertain`. That is a
   *conflict* rule, not a *proof*: nothing here demonstrates that the process
   holding the claim is the canonical owner of the desktop session rather than
   a second instance that raced for it.
4. **`OutcomeUnknown` reconciliation.** The runtime correctly refuses to
   promote an ambiguous outcome: `reconcile_remote_operation`
   (`crates/mgo-daemon/src/desktop_runtime/runtime.rs:716-766`) returns
   `ErrorCode::OutcomeUnknown` for an in-progress record with a recorded or
   unknown dispatch intent, and `initial_status`
   (`crates/mgo-daemon/src/desktop_runtime/runtime.rs:768-800`) drives the
   runtime into `BackendUncertain`. But the reconciliation source of truth is
   delegated to an external hook (`model.rs:1042,1065-1069`) that does not
   exist in this tree, so an ambiguous host event can never be promoted to a
   terminal outcome. The operation stays unknown and the lineage stays
   unusable until an operator resolves it.
5. **Native platform implementations.** All three `native.rs` scaffolds refuse
   every operation. There is no `CGEvent`, `SendInput`, `XTest`, portal,
   PipeWire, AT-SPI, UIA or Graphics Capture call anywhere in this change.

## 8. Evidence that does NOT exist

This job produced **source only**. Explicitly, the following evidence does not
exist and nothing in this report may be read as implying it:

* **No compile.** No `cargo build`, no `cargo check`, no `rustc` invocation.
  There is no compiler diagnostic, no type-check result and no
  "compiles cleanly" claim. Every API used by the new crates was verified by
  reading the frozen and item 109 sources, not by compiling against them.
* **No test run.** No `cargo test`, no test binary was produced or executed,
  no test output, no pass/fail count, no coverage figure. All 20 authored
  regressions (5 + 6 + 6 + 3) are unexecuted source.
* **No clippy. Formatting applied at landing.** No `cargo clippy` was run.
  The source landing ran `cargo fmt --all` and `cargo fmt --all -- --check`,
  and the landed tree is rustfmt-clean. This is formatting evidence only: no
  `cargo build`, `cargo check` or `cargo test` was run.
* **No runtime.** No daemon process was started, no desktop authority was
  constructed at runtime, no store was written, no audit record was emitted,
  no idempotency ledger was persisted.
* **No real device.** No macOS, Windows or Linux machine ran this code. No
  TCC grant, no UAC elevation, no Wayland compositor, no X11 session, no
  portal dialog and no Accessibility/Input Monitoring/UIA/XTest/AT-SPI path
  was exercised. Every `NotRealDeviceVerified` row in the capability matrix is
  unverified by construction.
* **No `Cargo.lock` regeneration.** Item 116 authoring hand-edited its lock
  file; that file was not landed. The committed `Cargo.lock` is unchanged at
  `b27cf58` and was never resolved, regenerated or validated by cargo.
* **No conformance vector update, no CI run, no benchmark.**
* **No permission was ever granted, simulated or bypassed.** There is no
  evidence of any working TCC, UAC, portal, AT-SPI or X11 integration, because
  none was attempted.
* **No PR, merge, tag, release or publication.** Item 116 authoring left the
  work uncommitted in the working tree, as required. The source landing was
  committed and pushed on `zhpigh/phase1-desktop-platform`
  (`ef3c8fcd10a56edde659c43f9d9417c1f1191c43`), followed by this item 122
  documentation-only commit. No pull request was opened, and no merge, tag,
  release or publication was performed.
* **No device, credential, account, message or user-data effect.**

## 9. Scope deviations and substitutions

1. **The three platform workspaces named in the task do not exist.** The task
   named `mgo-macos-full-implementation`, `mgo-windows-full-implementation` and
   `mgo-linux-full-implementation` as read-only sources. None of the three
   directories exists under `/Users/zhanping/orca/workspaces/mgo/`. The
   actual equivalents present in that tree are `mgo-macos-desktop-control`,
   `mgo-windows-desktop-control` and `mgo-linux-desktop-control`; these were
   read **read-only** to confirm the platform permission boundaries and their
   naming. No file in any of the three workspaces was created, modified or
   deleted, and no other workspace was touched.
2. **No `Cargo.lock` regeneration.** Item 116 authoring ran no cargo, so the
   lock file was hand-edited; it is unverified and is flagged as such. The
   landing did not carry the hand-edited lock file over: the committed
   `Cargo.lock` is unchanged at `b27cf58`.
3. **Formatting applied at landing.** Item 116 authoring skipped formatting.
   The source landing ran `cargo fmt --all` and `cargo fmt --all -- --check`,
   and the landed tree is rustfmt-clean. No `cargo build`, `cargo check`,
   `cargo test` or `cargo clippy` was run.
4. **Item 109 seam edited in exactly two places**, each a genuine defect with
   a pointable cause (section 2). Nothing else under
   `crates/mgo-daemon/src/desktop_runtime/` was changed. Those two edits were
   not landed: the landing left `crates/mgo-daemon` untouched, and item 121
   owns the fix.

## 10. Related documents

* Capability matrix (three sections): `docs/desktop-platform-capability-matrix-2026-12-06.md`
* This report: `docs/reports/desktop-platform-seam-integration-2026-12-06.md`
