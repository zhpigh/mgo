# Phase 1 phone platform integration — source-only report (2026-12-06)

Item 111: combine the item 110 daemon-local phone API bridge with the Android,
iPhone/iOS, and HarmonyOS platform slices into one source tree, behind a single
authoritative `SessionRuntime`.

**Evidence class: source/static only.** No compile, test, component, emulator, or
real-device evidence is claimed anywhere in this report. No Cargo command was
run. See §8 for the explicit list of evidence that does *not* exist.

## 1. Workspace, baseline, and placement

| Fact | Value |
| --- | --- |
| Workspace | `/Users/zhanping/orca/workspaces/mgo/phase1-phone-api-bridge` (the existing item 110 bridge workspace, per the coordinator placement correction) |
| Branch | `zhpigh/phase1-phone-api-bridge` |
| Immutable baseline ref | `refs/mgo/baselines/phase1-2026-12-06` — `git cat-file -t` reports **`tree`**, not a commit |
| Baseline ref mutation | none (read-only) |
| New worktree / commit / PR | none |

Because the baseline ref resolves to a tree, it cannot seed a worktree; the
coordinator directed the work to continue in the existing baseline-materialized
bridge workspace, which is what happened. No second worktree, no commit, no push,
no PR.

Frozen-path comparison against the baseline tree (`git diff <baseline> -- <path>`):

| Path | Working tree | Baseline tree | Diff |
| --- | --- | --- | --- |
| `crates/mgo-core/src/phase1` | present | present | none |
| `crates/mgo-protocol` | present | present | none |
| `docs/reviews/wp1-rescope-raw` | absent | absent | n/a |
| `reports/raw` | absent | absent | n/a |
| `target` | absent | absent | n/a |

No frozen WP1 domain/protocol contract was edited, and no frozen artifact was
reintroduced.

## 2. Exact authored change set

The index contains the baseline materialization (233 staged paths). Those staged
paths are **not** item 111 authored work, and `git diff HEAD --stat` therefore
over-reports the change. The item 111 authored set below is derived from
`git diff --name-status` (unstaged tracked edits) plus
`git ls-files --others --exclude-standard` (new files).

### 2.1 Tracked files modified for item 111

```
Cargo.lock
Cargo.toml
crates/mgo-backend-android/src/lib.rs
crates/mgo-daemon/Cargo.toml
crates/mgo-daemon/src/host_runtime/claim.rs
crates/mgo-daemon/src/host_runtime/mod.rs
crates/mgo-daemon/src/host_runtime/runtime.rs
crates/mgo-daemon/src/lib.rs
```

`git diff --stat` for these: 8 files, 146 insertions, 34 deletions.

### 2.2 New active source files

```
crates/mgo-backend-android/src/device.rs
crates/mgo-backend-android/src/error.rs
crates/mgo-backend-android/src/mock_transport.rs
crates/mgo-backend-android/src/transport.rs
crates/mgo-backend-harmonyos/Cargo.toml
crates/mgo-backend-harmonyos/src/lib.rs
crates/mgo-backend-ios/Cargo.toml
crates/mgo-backend-ios/src/adapter.rs
crates/mgo-backend-ios/src/error.rs
crates/mgo-backend-ios/src/lib.rs
crates/mgo-backend-ios/src/mock.rs
crates/mgo-backend-ios/src/model.rs
crates/mgo-backend-ios/src/public_boundary.rs
crates/mgo-daemon/src/host_runtime/android.rs
crates/mgo-daemon/src/host_runtime/harmonyos.rs
crates/mgo-daemon/src/host_runtime/ios.rs
crates/mgo-daemon/src/phone_api/platform_tests.rs
```

### 2.3 Item 110 starting files retained in the delivered source set

```
crates/mgo-daemon/src/phone_api/dto.rs
crates/mgo-daemon/src/phone_api/mod.rs
crates/mgo-daemon/src/phone_api/tests.rs
docs/reports/phone-api-bridge-implementation-2026-12-06.md
```

`phone_api/mod.rs` gained the `platform_tests` module registration, and
`phone_api/tests.rs` gained the shared `pub(super)` deterministic test support
(`MemoryStorage`, `MemoryAudit`, `MemoryJournal`, `AllowClaimAuth`, `MockVerifier`,
`MockRemotePrincipals`, `context`, `empty_request`, `accepted_grant`,
`OP_1..OP_3`) plus a durable `MemoryStorage` that persists a cloned
`ClaimLedgerSnapshot` so a fresh process can be constructed over persisted
storage alone.

### 2.4 Imported source retained but NOT compiled, exported, or referenced

These files remain on disk as reference material. None is module-declared in any
`lib.rs`/`mod.rs`, none is re-exported, and no active file references them:

```
crates/mgo-backend-android/src/adb.rs
crates/mgo-backend-android/src/human.rs
crates/mgo-backend-android/src/journal.rs
crates/mgo-backend-android/src/mock.rs
crates/mgo-backend-harmonyos/src/idempotency.rs
crates/mgo-backend-harmonyos/src/observation.rs
crates/mgo-backend-harmonyos/src/wp1.rs
crates/mgo-backend-ios/src/journal.rs
```

### 2.5 This report

```
docs/reports/phase1-phone-integration-source-2026-12-06.md
```

## 3. One authoritative runtime

* `SessionRuntime<S, A, J>` remains the only owner of claims, leases, session
  state, fence transitions, queue admission, durable idempotency, audit and
  fence-journal evidence, human credentials/grants/provenance, and recovery.
* The phone API dispatcher (`crates/mgo-daemon/src/phone_api/mod.rs`) holds only
  `Arc<SessionRuntime<S, A, J>>`; it performs version/scope/wire conversion and
  delegates every mutation to a runtime method.
* Wire DTOs in `phone_api/dto.rs` are closed, additive, and separate from the
  frozen WP1 domain types; every caller string is converted into a typed frozen
  value before admission (`DeviceId`, `SessionId`, `ClaimId`, `ClaimEpoch`,
  `FenceEpoch`, `OperationId`, `GrantId`, `IdempotencyKey`, `AuthorityScope`,
  `ActionEnvelope`, `HumanActionSubmission`).
* `SubmitHuman` derives the human actor from the runtime-issued grant
  provenance, never from caller assertion.
* Active-module audit: the only `next_grant` counter in active source is
  `crates/mgo-daemon/src/host_runtime/runtime.rs`. The imported
  `crates/mgo-backend-android/src/human.rs` grant counter, the imported
  `crates/mgo-backend-harmonyos/src/wp1.rs` grant counter and process-local
  completed-request idempotency map, and the imported iOS runtime journal are
  all inactive (§2.4).

### 3.1 Additive `InputAdapter` extension

`InputAdapter` gained three hooks with default no-op implementations, so every
pre-existing adapter stays source compatible:

```rust
fn bind_session(&self, _session: &DeviceSession) -> Result<(), ErrorCode>
fn bind_recovery(&self, _binding: &RecoveryBinding) -> Result<(), ErrorCode>
fn release_human_grant(&self, _session: &DeviceSession, _grant_id: &GrantId)
    -> Result<(), ErrorCode>
```

`RecoveryBinding` is a cleanup-only identity issued from durable claim data
after restart; it cannot authorize AI or human input.

### 3.2 Claim/open composed with adapter binding

`SessionRuntime::open_claimed_session` now binds the adapter as part of opening
the claimed session. On binding failure the runtime fails closed: the session is
stored as `Fenced`, `cleanup_confirmed` becomes false, a best-effort
`cancel_and_confirm` runs, the claim authority enters
`AuthorityHealth::OwnershipUncertain`, and the adapter error is returned.

`SessionRuntime::authority_scope()` exposes the immutable scope so the additive
wire conversion can validate against it without creating a second scope owner.

### 3.3 Grant release semantics

Release revokes the grant in memory first, then clears adapter-local transient
human state, then records the audit event. It never advances the runtime fence
and never advances an adapter fence — the existing fence stays authoritative.
If adapter cleanup fails, `cleanup_confirmed` becomes false (later mutation is
blocked until recovery) and the adapter error is returned after a successful
audit write; if the audit write fails, the audit block stays sticky and
`AuditUnavailable` is returned.

## 4. Platform backends behind the `InputAdapter` boundary

| Platform | Active backend surface | Deliberately excluded | Authority behavior |
| --- | --- | --- | --- |
| Android | `device` (transport + descriptor models), `error`, `mock_transport` (new transport-only mock), `transport` (ADB) | imported `adb`, `human` (grant registry), `journal`, `mock` | `AndroidInputAdapter<T: AndroidTransport>`; binds typed device/session/claim/fence; rejects recovery-only binding for dispatch; adopts the runtime-issued fence on cancellation without advancing it |
| iOS | `adapter` (`IosAdapter` port + separate `HumanTakeoverVerifier` port), `error`, `mock`, `model`, `public_boundary` | imported `journal`; the platform `IosRuntime` is neither imported nor compiled | `IosInputAdapter` over `Arc<dyn IosAdapter>`; the numeric platform-session mapping is caller-supplied correlation, never authority; runtime actor ID is passed through to the backend |
| HarmonyOS | `lib.rs` low-level port only: capability inventory, device `SessionState`, `HarmonyTransport`, `TransportFailure`, `MockHarmonyTransport`, `HarmonyControlSession` | imported `wp1` facade, `idempotency`, `observation`; `MockHarmonySession`/`MockHarmonyBackend`; `SessionState::HumanOwnsControl`; process-local completed-request map; fence-advancing `release_human` | `HarmonyOsInputAdapter<T: HarmonyTransport>`; `initialize_fence` adopts the runtime fence; `initialize_authoritative_fence` accepts the current or immediately-next fence and rejects skipped epochs |

The Android transport is synchronous, so the adapter cancels under the same
operation mutex as input. It does not claim to cancel an independent process or
an ADB server, and it does not call transport shutdown as part of a fence.

`PublicPlatformBoundary` (iOS) returns `Unsupported` for every real-device
operation; no production host-to-iPhone control capability is claimed. The
HarmonyOS slice is mock-only and opens no device, network, or host-input
channel.

## 5. The three HarmonyOS gates

### Gate 1 — grant-release fence semantics

Resolved as *grant-only release at the existing fence*. The frozen `FenceTrigger`
has no release variant, and the frozen human contract makes a grant separately
revocable (`HumanActionGrant.state`/`revoked_at`) while `validate_human_action`
rejects non-active grants and fence mismatch. The runtime therefore revokes the
grant and leaves the fence untouched; adapter-side cleanup clears transient
takeover state only. The imported HarmonyOS fence-advancing `release_human`
operation was not imported and the active crate has no release operation at all.

### Gate 2 — `claim_open` composition with `initialize_fence`

`SessionRuntime::open_claimed_session` calls `InputAdapter::bind_session` with
the runtime-issued `DeviceSession`; the HarmonyOS adapter implements
`bind_session` by delegating to `HarmonyOsInputAdapter::initialize_fence`,
which adopts `session.fence_epoch` through
`HarmonyControlSession::initialize_authoritative_fence`. Neither side advances
the other: the runtime keeps the authority, the adapter keeps a device-domain
fence guard. Binding failure fails the open closed (§3.2).

### Gate 3 — fresh-process recovery

Resolved with a narrowly scoped authoritative recovery-binding capability. The
durable claim ledger remains the owner of the claim epoch and fence
high-water marks, and now also projects cleanup-only bindings:

```rust
pub fn recovery_bindings(&self) -> Vec<super::runtime::RecoveryBinding>
```

`RecoveryBinding` carries device, session, claim, claim epoch, and fence epoch
derived from the retained durable lease; no session, grant, or authority is
reconstructed. `SessionRuntime::finish_recovery` binds that identity to the
adapter, performs cancellation/confirmation, and only then confirms durable
cleanup. All three platform adapters reject a recovery-only binding for normal
dispatch, so a stale envelope cannot be replayed through the cleanup path; a
fresh typed claim and session are required afterwards.

## 6. Authored deterministic regressions (source-level)

New file: `crates/mgo-daemon/src/phone_api/platform_tests.rs`.

| Test | Covers |
| --- | --- |
| `android_dispatcher_uses_transport_without_a_second_authority` | typed claim/open + adapter binding, stale session, stale fence, AI admission, duplicate-in-progress and duplicate-terminal idempotency, AI dispatch with the runtime actor/fence, human takeover fence advance 1→2, grant actor provenance, human dispatch, grant release, post-release AI at the same fence, released-grant rejection, emergency fence 2→3, stale envelope rejection after the emergency fence |
| `iphone_dispatcher_uses_platform_port_without_ios_runtime` | the same generic flow over the iOS port with the platform runtime excluded |
| `harmonyos_dispatcher_composes_claim_open_with_fence_binding` | the same generic flow over the HarmonyOS mock, plus the assertion that the adapter fence reaches 3 through runtime-issued fences only |
| `android_fresh_process_recovery_binds_cleanup_only_identity` | new runtime + new adapter over persisted durable storage only; recovery binds cleanup-only identity; no session survives; the old envelope cannot use the recovery-only binding; a fresh typed claim/session dispatches successfully |
| `iphone_fresh_process_recovery_binds_cleanup_only_identity` | the same fresh-process recovery flow over the iOS port |
| `harmonyos_fresh_process_recovery_uses_durable_binding_and_requires_new_claim` | the same fresh-process recovery flow over the HarmonyOS mock, plus the assertion that the backend fence is 2 after a fresh claim on top of the recovered fence |

Retained item 110 dispatcher suite in `crates/mgo-daemon/src/phone_api/tests.rs`
remains the source-level coverage for typed claim/open and AI dispatch, stale
identity/fence rejection, duplicate idempotency, human takeover and grant
provenance, wire rejection of asserted human authority, emergency fence,
credential failure and replay, sticky audit outage, same-process recovery,
malformed/oversized/unknown-version requests, UI-reference binding, and legacy
protocol separation.

## 7. Static evidence actually performed

| Check | Command | Result |
| --- | --- | --- |
| Formatting (active authored sources) | `rustfmt --edition 2024 --check` over all active authored Rust files (§2.1–§2.3) | exit 0, no output |
| Whitespace (item 111 edits) | `git diff --check` | clean (exit 0) |
| Whitespace (baseline-materialized index) | `git diff --cached --check` | exit 2 — pre-existing trailing whitespace in `crates/mgo-harness/reports/wp5-frozen-wp1-refresh-2026-12-06.md`, `docs/reports/wp10-frozen-wp1-refresh-2026-12-06.md`, `docs/reviews/wp100-first-integration-report.md`. These are baseline-materialized documents, not item 111 edits, and were left unmodified. |
| Frozen contracts | `git diff refs/mgo/baselines/phase1-2026-12-06 -- crates/mgo-core/src/phase1 crates/mgo-protocol` | empty |
| Duplicate authority | identifier scan (`next_grant`, completed-request/idempotency maps, grant counters) restricted to active files | only `runtime.rs` matches |
| Inactive-module leakage | scan for `crate::human` / `crate::journal` / `crate::adb` / `crate::mock` / `crate::wp1` / `crate::idempotency` / `crate::observation` and matching `mod` declarations | only inactive files match, plus the active `crates/mgo-backend-ios/src/lib.rs:9 mod mock;` (expected) |
| Frozen symbol existence | targeted greps for `expose_to_authenticated_adapter`, `validate_bounds`, `SchemaVersion::RESULT_V1`, `EffectConfirmation::NotRequested`, `DeliveryDisposition::DeliveredUnverified`, `DeviceSessionState`, `HumanActionRequest`, `ErrorCode` variants, `ControlError` variants, and the iOS/Android/HarmonyOS port signatures | all present |

One formatting-only `rustfmt --edition 2024` (mutating) invocation was applied
earlier to six imported iOS files (`adapter.rs`, `journal.rs`, `lib.rs`, `mock.rs`,
`model.rs`, `public_boundary.rs`). It changed layout only; no semantic edit and
no Cargo command was involved. The mutating invocation went beyond the
`--check` allowance and is disclosed here for completeness.

## 8. Evidence that does NOT exist

* No `cargo build`, `cargo check`, `cargo test`, `cargo clippy`, `cargo fmt`,
  `cargo metadata`, or any other Cargo command was executed.
* No unit, integration, conformance, or component test result exists. Every
  test named in §6 is an *authored source* artifact only.
* No emulator, simulator, real Android/iPhone/HarmonyOS device, ADB, HDC, XPC,
  network, or external-service interaction occurred. The ADB transport and the
  iOS public boundary are source-only.
* No crash dump, log, screenshot, or device artifact was produced.
* The item 110 report `docs/reports/phone-api-bridge-implementation-2026-12-06.md`
  is retained as evidence of the bridge slice; it is not item 111 evidence.

## 9. Unresolved compile risks and source-review observations

Nothing in this delivery was type-checked, so compile errors may remain in the
new adapter, DTO, and test sources. Highest-risk areas, in order:

1. **New adapter and test sources** — `crates/mgo-daemon/src/host_runtime/{android,ios,harmonyos}.rs`
   and `crates/mgo-daemon/src/phone_api/{dto,platform_tests}.rs` are new and
   were never passed to a compiler. Borrow-checker and type-inference
   interactions (notably the `MutexGuard` re-borrow patterns in
   `IosInputAdapter::cancel_and_confirm` and the `HarmonyOsInputAdapter`
   binding/control lock ordering) are the most likely failure sites.
2. **Imported source corrected for the frozen core** — the Android imported
   source referenced `ControlError::AuditUnavailable` and `Backend::as_any`,
   which do not exist in the frozen `mgo-core`; both were corrected in the
   preserved files. Those files are inactive, so the corrections are currently
   unverified by any compiler.
3. **iOS mock pairing** — the mock's `mgo_peer::pairing` call was matched
   statically against the frozen `mgo-peer` signature, but not type-checked.
4. **Daemon manifest wiring** — `mgo-daemon` now depends on the three backend
   crates; the `Cargo.lock` entries were edited by hand, so a real
   `cargo metadata --locked` run may still report drift.
5. **Adapter error mappings** — the `ControlError` mapping in the HarmonyOS
   adapter is exhaustive over the frozen nine-variant enum, and the Android
   mapping covers every `AndroidError` variant, but neither was compiled.

Source-review observations that were deliberately **not** changed:

* `SessionRuntime::commit_fence` does not gate on `cleanup_confirmed` at entry.
  It validates claim authority, durably advances the fence, and performs
  cancellation/confirmation even when cleanup was previously uncertain. This
  matches the fail-closed emergency/recovery intent (an emergency fence must be
  able to advance even after an uncertain cleanup), and normal mutations
  (`submit_ai`, `dispatch_next`, `submit_human`) still reject while
  `cleanup_confirmed` is false. Changing frozen fence semantics speculatively
  was out of scope, so this is recorded rather than modified.
* Same-process recovery on a platform adapter that already holds a binding may
  be rejected by `bind_recovery` (the adapters refuse a second binding). The
  required fresh-process recovery path uses a new adapter and is covered by the
  authored regressions; the same-process behavior against an already-bound
  platform adapter is unverified.

## 10. Deferred validation for a later heavy slot (not run here)

```sh
cargo metadata --locked --format-version 1 >/dev/null   # lockfile/manifest drift
cargo fmt --all -- --check                              # workspace-wide formatting
cargo check --workspace --all-targets                    # first type-check of the new sources
cargo clippy --workspace --all-targets -- -D warnings
cargo test -p mgo-backend-android -p mgo-backend-ios -p mgo-backend-harmonyos
cargo test -p mgo-daemon phone_api                        # dispatcher + platform regressions
cargo test -p mgo-conformance -p mgo-protocol -p mgo-core
```

Device-level validation (out of scope here, and requiring real hardware or
emulators): ADB transport against an authorized Android device, the iOS
`PublicPlatformBoundary` against a paired device, and HarmonyOS HDC against a
HarmonyOS device. None of these may be attempted until the source compiles and
the deterministic suites pass.

## 11. Constraints honored

* Source/static work only: no Cargo, build, test, Clippy, download, benchmark,
  live daemon/device/HDC, credential, account, message, data, external-service,
  or permission-changing operation.
* `rustfmt --edition 2024 --check` and `git diff --check` used as allowed.
* No commit, push, PR, merge, release, publish, clean, delete, or evidence
  removal; all source and evidence preserved.
* No frozen contract was changed and no second authority was created. Where a
  frozen contract could not accommodate a requirement, the boundary was kept
  additive (wire DTOs, adapter binding hooks, recovery-binding capability)
  rather than modified.
* No synthetic `"local"` device identity, no process-local counter used as
  authority, no `mgo-protocol` change, no platform-local runtime retained as
  active code, and no `target/`, raw-evidence, or baseline-ref modification.
