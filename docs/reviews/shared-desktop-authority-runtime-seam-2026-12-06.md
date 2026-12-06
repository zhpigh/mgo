# Shared desktop authority and runtime seam (Orca item 109)

Status: implementation complete as source and deterministic mock regressions only.
No compilation, no test execution, no runtime execution, and no native-platform
validation were performed for this item. The machine-wide heavy slot was held
throughout, so `cargo`, `just check`, builds, and tests were prohibited.

Authoritative baseline: `refs/mgo/baselines/phase1-2026-12-06`
Baseline tree: `e526ac3a227ac710c47093f28547139b37b05a07`

## 1. Problem this seam solves

Frozen WP1 desktop targets are correctly represented with `device_id: None`
(`crates/mgo-core/src/phase1/target.rs`, `TargetClaimScope::device_id` is
`Option<DeviceId>` and must equal `AuthorityScope::device_id`). The existing
WP3 runtime paths are connected-phone scoped: `InputAdapter`
(`crates/mgo-daemon/src/host_runtime/runtime.rs`) requires `DeviceSession` /
`ActionEnvelope` / `DeviceId`, and the durable host ledger is keyed by
`DeviceId` (`crates/mgo-daemon/src/host_runtime/claim.rs`,
`ClaimRequest.device_id`).

This item adds a target-general desktop authority/runtime seam that keeps
`device_id: None`, reuses the frozen WP1 authority/session/claim/result/
idempotency/audit contracts, and leaves the phone `DeviceId` path untouched.
No frozen contract was modified.

## 2. Module boundary

All new code is additive and daemon-local:

| File | Lines | Role |
| --- | --- | --- |
| `crates/mgo-daemon/src/desktop_runtime/mod.rs` | 12 | Module surface and re-exports |
| `crates/mgo-daemon/src/desktop_runtime/model.rs` | 1407 | Authority model, ports, canonical PeerBridge binding |
| `crates/mgo-daemon/src/desktop_runtime/mock_store.rs` | 1343 | Deterministic in-process durable store |
| `crates/mgo-daemon/src/desktop_runtime/runtime.rs` | 1227 | Runtime, admission, dispatch, recovery, audit |
| `crates/mgo-daemon/src/desktop_runtime/tests.rs` | 1457 | Deterministic mock regressions |

Tracked additions outside the new directory are limited to
`crates/mgo-daemon/src/lib.rs` (`pub mod desktop_runtime;`),
`crates/mgo-daemon/Cargo.toml` (explicit `serde` dependency) and `Cargo.lock`
(the matching `mgo-daemon` dependency entry).

## 3. Implemented behavior, with exact source references

### 3.1 Target-general authority model

- `validate_desktop_scope` (`model.rs:1310`) accepts only
  `TargetKind::DesktopApp` scopes with `device_id: None`, `app_id: Some(..)`,
  `surface_id: None`, and direction `LocalDesktop` or `ConnectedComputer`.
- `DesktopAuthorityConfig` (`model.rs:64`) bounds claim TTL
  (`MAX_CLAIM_TTL_MS = 60_000`, `model.rs:49`) and target-lease TTL
  (`MAX_TARGET_LEASE_TTL_MS = 300_000`, `model.rs:50`), and fixes the
  heartbeat interval, claim safety margin and idempotency retention.
- `DesktopBackendBinding` (`model.rs:114`) is the device-free binding:
  authority scope, session id, daemon boot/instance, backend instance,
  transport generation, and a reserved `destination_epoch` that canonical
  remote leases always set to `0`.
- `DesktopRequestContext` (`model.rs:107`) carries the caller's request id and
  correlation id. The runtime never synthesizes identifiers.
- `DesktopFenceEvidence` is additive target-general fence evidence, because the
  frozen `FenceJournalRecord` requires a `DeviceId` and cannot represent a
  desktop target.
- `DesktopAuthoritySnapshot` (`model.rs:461`) is the durable state:
  claims, sessions, leases, idempotency records, activation receipts, fence
  evidence, per-lineage claim/session/fence/transport high-water marks, audit
  high-water and both clock domains. `DesktopAuthoritySnapshot::validate`
  (`model.rs:479`) cross-checks scope validity, session/claim/actor identity,
  claim TTL bounds against configuration, equal wall/monotonic lease TTLs,
  high-water consistency, fence evidence against the retained session,
  idempotency identity against the retained session, and the requirement that a
  live `ConnectedComputer` session has a matching activation receipt
  (`Prepared` for `Open`, `Confirmed` for `Ready`/`Degraded`).

### 3.2 Transitions, generations, TTL and stale-epoch rejection

The deterministic store implements one atomic compare-and-apply boundary:

- `DesktopAuthorityStore::apply(expected_revision, command)` (`model.rs:956`),
  implemented by `MockDesktopAuthorityStore` (`mock_store.rs:112`). The store
  clones the current snapshot, applies the transition to the candidate, calls
  `state.validate()` and only then publishes it (`mock_store.rs:107`).
- Claim/session/fence generations advance monotonically per target lineage in
  `connect` (`mock_store.rs:346`); a stale epoch is rejected with
  `ErrorCode::StaleClaim` / `StaleSession` / `StaleFence`.
- `check_claim_identity` (`mock_store.rs:179`) enforces the exact durable
  claim id, claim epoch, fence epoch, scope and session for every claim-bound
  operation, including lease release cleanup.
- `check_ready_session` (`mock_store.rs:280`) requires a live `Ready`/`Degraded`
  session whose session, fence and claim high-water marks are current, whose
  local lease is still active and unexpired on both clocks, or whose remote
  activation receipt is `Confirmed` and unexpired on the monotonic clock.
- Local target leases (`lease`, `mock_store.rs:568`) are rejected for
  `ConnectedComputer` sessions so that direction D can never acquire a second,
  local-only lease authority; only one active local lease may exist per local
  desktop session.
- Human takeover (`runtime.rs:393`), explicit fence (`runtime.rs:374`) and
  release (`runtime.rs:405`) each advance the fence epoch, revoke the claim,
  invalidate active leases and request adapter cancellation.

### 3.3 Durable idempotency and no double dispatch

- `reserve` (`mock_store.rs:737`) creates the durable `IdempotencyRecord`
  keyed by the frozen target-general `IdempotencyKeyScope` before any backend
  I/O.
- `record_dispatch_intent` (`mock_store.rs:799`) durably records
  `DispatchIntent::Recorded` before the adapter is invoked, and a repeated
  intent is a no-op outcome.
- `commit` (`mock_store.rs:826`) stores the backend receipt and the
  target-general `TargetOperationResult` and cross-checks them with
  `validate_receipt_against_target_result` (`model.rs`) and the frozen
  `ResultSemantics::validate`.
- `input` (`runtime.rs:568`) resolves a retained duplicate first
  (`retained_input_outcome`, `runtime.rs:535`), so a duplicate idempotency key
  returns the retained in-progress or terminal record and never reaches the
  adapter.
- `unknown_result_for_record` (`model.rs:1326`) synthesizes the frozen-consistent
  terminal result for recovery: recorded or unknown dispatch intent becomes
  `OutcomeUnknown`, an unrecorded intent becomes fenced and not dispatched.

### 3.4 Runtime seam and adapter contract

- `DesktopInputAdapter` (`model.rs:992`) is backend I/O only: it takes a
  `TargetActionEnvelope` plus the durable reservation time and the actual
  dispatch time, and returns the backend receipt and result. It carries no
  `DeviceId`, no authority epochs, no idempotency and no peer ownership. The
  phone `InputAdapter` is unchanged.
- `DesktopAuthorityRuntime` (`runtime.rs:145`) owns admission, durable
  transitions, dispatch, fencing, recovery and audit.
- `load_validated_snapshot` (`runtime.rs:133`) validates every snapshot read
  from the store, and `apply` (`runtime.rs:228`) validates the snapshot
  returned by the store before the runtime revision advances. A store that
  returns an inconsistent snapshot is treated as `DesktopStoreError::Corrupt`.
- Admission is fail-closed: `ensure_admission` (`runtime.rs:218`) refuses
  ordinary mutations while the runtime is `BackendUncertain`,
  `OwnershipUncertain`, `HandoffPending` or `ControlDisabled`. Only fence,
  takeover, release, recovery and activation *confirmation* bypass admission,
  because they are the fail-closed evidence path.
- A restored runtime starts fail-closed: `initial_status`
  (`runtime.rs:768`) reports `BackendUncertain` for retained in-progress or
  `OutcomeUnknown` operations and for prepared activation receipts, and
  `OwnershipUncertain` while any live claim or session is retained.

### 3.5 PeerBridge delegation (no second peer state machine)

- Frozen WP1 transfer cannot express a desktop direction-D endpoint:
  `is_host_mediated` accepts only `ControlDirection::ConnectedPhone` and
  `is_phone_resident` only `ControlDirection::LocalPhone`
  (`crates/mgo-core/src/phase1/transfer.rs`). This item therefore does **not**
  bypass or extend frozen transfer.
- Instead, direction D is delegated through the canonical owner:
  `DesktopPeerBridgeBinding` (`model.rs:1029`) and
  `CanonicalDesktopPeerBridgeBinding` (`model.rs:1084`) call the canonical
  `PeerBridgePort::issue_remote_lease`
  (`crates/mgo-peer/src/session/port.rs`) with the canonical
  `PeerAuthorityHook` / `PeerPolicyHook` / `PeerAuditHook`. The canonical
  owner remains the only peer state machine; the desktop runtime only supplies
  hooks and records already-authorized evidence.
- Actor correctness is proven before any durable preparation: the binding maps
  the remote principal, validates the mapping, requires
  `ActorClass::AiOrUntrustedSameUser` and requires the mapped actor id to equal
  the actor named by the durable receipt. Policy is authorized before
  preparation as well, so a definitive denial cannot leave a prepared receipt
  behind.
- `PrevalidatedPeerAuthority` (`model.rs:1043`) hands the canonical owner the
  exact mapping that was validated for the durable receipt, so the delegated
  issuance cannot resolve a different actor. It returns the retained mapping
  only for the identical request and delegates authorization and reconciliation
  unchanged.

### 3.6 Remote activation, lost acknowledgment and recovery

- `DesktopActivationReceipt` (`model.rs:276`) is durable evidence with a
  `Prepared` and a `Confirmed` state, an exact session, the expected
  `RemoteLease`, backend exclusivity evidence and a monotonic expiry.
- The expected lease is prepared durably **before** canonical I/O. Canonical
  issuance mutates canonical frozen lease state before its own audit
  acknowledgment (`crates/mgo-peer/src/session/mod.rs`,
  `issue_frozen_remote_lease`), so an acknowledgment can be lost. Blind
  retry is not safe because canonical lease insertion is deliberately not
  idempotent; therefore a duplicate prepared receipt is **not** treated as an
  acknowledgment and returns `ErrorCode::OutcomeUnknown` with backend
  uncertainty.
- A prepared `ConnectedComputer` session carries the expected remote lease,
  because frozen `TargetSession::validate` requires a remote lease for every
  `ConnectedComputer` session, but its state stays `Open`, so it is never
  usable authority.
- `DesktopActivationRecovery` (`model.rs:1255`) is the canonical-owner proof
  port. `recover_with_activation_recovery` (`runtime.rs:436`) fences all prior
  live authority first, requests adapter cancellation and confirmation, and
  then asks the canonical owner to prove the retained lease. Proof must return
  exactly the retained lease; anything else (missing provider, error, or a
  different lease) leaves the receipt unresolved and the runtime
  `BackendUncertain`. A confirmed proof never revives a fenced session.
- A newly prepared remote activation must strictly advance the session, claim,
  fence and transport generations of its lineage
  (`mock_store.rs:1207`). Direction-D activation also rejects a coexisting
  live local claim and removes obsolete non-live local claim state.

### 3.7 Audit, error mapping and correlation

- `AuditMetadata` (`runtime.rs:916`) attributes every event to the target,
  lineage, full authority scope, request id and correlation id, with
  `device_id: None`. Events reuse the frozen `AuditEvent` vocabulary:
  `ClaimChanged`, `LeaseChanged`, `ActionAdmitted` (with
  `redact_action`), `ActionDispatched`, `ActionResult`, `FenceChanged`,
  `RecoveryDecision`, and `RemoteLeaseIssued` for a confirmed direction-D
  activation. A prepared activation is deliberately **not** audited, because it
  is not an acknowledged activation.
- The confirmed activation audit now names the canonical remote actor
  (`ActorClass::AiOrUntrustedSameUser`) instead of an unattributed system
  actor.
- `DesktopStoreError` (`model.rs:899`) and `DesktopRuntimeError`
  (`model.rs:912`) map onto the frozen `ErrorCode` taxonomy and the frozen
  `ContractError` set; `PeerBridgeError` conversions follow the frozen
  `From<PeerBridgeError> for ErrorCode` mapping.

## 4. Deterministic mock regressions

`crates/mgo-daemon/src/desktop_runtime/tests.rs` contains fifteen deterministic
regressions. They are source-only; they were not executed.

| Test | Line | Covers |
| --- | --- | --- |
| `desktop_lifecycle_preserves_none_device_identity_and_no_double_dispatch` | 828 | connect → claim → observe → input → human takeover → release → reconnect, `device_id: None`, no double dispatch |
| `stale_fence_is_rejected_without_advancing_authority` | 929 | stale fence rejection |
| `expired_lease_fails_closed_and_recovery_fences_owner` | 950 | expired lease, fail-closed recovery |
| `second_active_local_lease_is_rejected_without_replacement` | 998 | single active local lease |
| `expired_lease_can_be_released_without_renewing_authority` | 1034 | cleanup after expiry, stale claim epoch rejected first |
| `backend_failure_is_retained_and_recovery_does_not_redispatch` | 1102 | backend failure retention, no re-dispatch |
| `duplicate_key_conflict_is_rejected_without_second_dispatch` | 1149 | duplicate idempotency key |
| `audit_failure_disables_mutation_but_retains_committed_result` | 1167 | audit failure disables control, retained result still readable |
| `unavailable_production_store_fails_closed` | 1193 | production store gap fails closed |
| `restored_runtime_is_fail_closed_until_recovery_fences_prior_owner` | 1206 | restored runtime fail-closed, recovery fencing, adapter cancellation |
| `activation_actor_mapping_mismatch_is_rejected_before_preparation` | 1263 | actor mismatch rejected before any durable preparation |
| `lost_activation_ack_is_recoverable_from_durable_receipt` | 1281 | lost activation acknowledgment, durable prepared receipt, proof-based recovery without reissue |
| `new_remote_activation_requires_fresh_generations` | 1361 | stale session/claim/fence/transport generations rejected |
| `confirmed_remote_lease_duplicate_does_not_reissue` | 1405 | confirmed duplicate does not reissue, single mapping reuse, audit actor attribution |
| `durable_claim_and_audit_remain_target_attributed` | 1449 | target-attributed durable claim and audit |

## 5. Durable-store status

- **Deterministic mock store** (`mock_store.rs`): process-local, in-memory,
  atomic compare-and-apply. It is a deterministic test double, not production
  durability. It does not survive process restart.
- **Production store**: **not implemented and not available.**
  `UnavailableDesktopAuthorityStore` (`model.rs:967`) fails every load and
  every apply with `DesktopStoreError::Unavailable`. There is deliberately no
  file-backed store: a crash-safe cross-platform implementation (write-ahead
  log plus atomic rename, fsync ordering, and torn-write recovery) could not be
  built and reasoned about safely under the resource and time constraints of
  this item, so the boundary fails closed instead of shipping a store whose
  durability guarantees cannot be claimed.
- Durable idempotency is implemented inside the store boundary and is
  independent of session, claim and transport identity: it is keyed by the
  frozen `IdempotencyKeyScope` (scope + target + actor + key) and survives
  session, claim, fence and transport changes.

## 6. Remaining gaps and unvalidated areas

Production obligations that remain with the caller, not with this item:

1. **Production durable store** (section 5).
2. **Authenticated remote-principal mapping.** The supplied
   `DesktopPeerAuthorityHook` fails closed for every mapping request; a real
   pairing/authentication provider must be wired.
3. **Canonical-owner proof implementation.** `DesktopActivationRecovery` is a
   port; a production implementation must prove a retained remote lease from
   the canonical peer state machine.
4. **Definitive absence.** The recovery port can only prove that a lease
   exists. There is no path that proves a canonical issuance never happened,
   so a prepared receipt whose canonical call definitively never ran stays
   unresolved until a reconciliation implementation is approved. This is
   fail-closed, not a silent success.
5. **`OutcomeUnknown` reconciliation.** There is no public API that resolves a
   retained `OutcomeUnknown` input operation or clears `BackendUncertain`
   after an external reconciliation. Retained unresolved records are
   deliberately kept beyond the normal retention window, which means the
   fail-closed evidence can grow until such an API exists.
6. **Fence history.** `fence_evidence` retains only the latest evidence per
   lineage, not a full fence journal.
7. **Audit sink.** `NoopDesktopAuditSink` exists for tests and is not an
   authoritative production audit sink; a production sink is required, and
   audit failure currently sets `ControlDisabled`.
8. **Cancellation semantics.** Fence audit is appended before the adapter
   cancellation request, so `FenceAuditTransition.cancellation_requested` is
   currently `false` and `queued_ai_removed` is `0` (this runtime owns no
   separate AI queue). A cancellation that cannot be confirmed leaves the
   runtime `BackendUncertain`, while the durable fencing outcome is still
   returned to the caller.
9. **Safety-transition audit failures.** Fence, takeover, release, recovery
   and activation confirmation return their durable outcome even if the audit
   append fails; the runtime then reports `ControlDisabled`. The durable
   transition is deliberately not rolled back.
10. **Recovery report timing.** `DesktopAuthorityOutcome::Recovered` carries
    the atomic pre-proof recovery report. A proof that succeeds afterwards can
    still move the runtime status to `Available` while
    `report.unresolved_activation_receipts` retains the lease id of the
    receipt that was just confirmed. The report describes the recovery
    transition; the runtime status describes the post-proof state.
11. **Duplicate confirmed activation.** A duplicate call returns the retained
    confirmed lease, including after the retained session has been fenced or
    the lease has expired. It does not revive any authority; live use still
    requires a usable session.
12. **Platform-specific gaps.** No desktop backend, transport, window/UI
    automation, OS human-input watcher or native API is implemented here. The
    seam only defines the adapter contract that such a backend must satisfy.
    The prior Linux desktop spike remains mock/scaffold-only
    (`docs/reviews` in the `mgo-linux-desktop-control` workspace) and is not
    wired into this runtime.
13. **Unvalidated areas.** Nothing in this item was compiled, executed or
    exercised against a real desktop, a real peer or a real store. The
    deterministic regressions are source-level assertions only.

## 7. Changed files relative to the baseline

Baseline: `e526ac3a227ac710c47093f28547139b37b05a07`.

Tracked modifications (`git diff --name-status <baseline>`):

```
M	Cargo.lock
M	crates/mgo-daemon/Cargo.toml
M	crates/mgo-daemon/src/lib.rs
```

Untracked additions belonging to this item:

```
A	crates/mgo-daemon/src/desktop_runtime/mod.rs
A	crates/mgo-daemon/src/desktop_runtime/model.rs
A	crates/mgo-daemon/src/desktop_runtime/mock_store.rs
A	crates/mgo-daemon/src/desktop_runtime/runtime.rs
A	crates/mgo-daemon/src/desktop_runtime/tests.rs
A	docs/reviews/shared-desktop-authority-runtime-seam-2026-12-06.md
```

No frozen WP1 source, no `crates/mgo-protocol`, no frozen contract or review
document, no `target/`, no `reports/raw` and no `docs/reviews/wp1-rescope-raw`
content was modified. Verified with
`git diff --name-status e526ac3a227ac710c47093f28547139b37b05a07 -- crates/mgo-core crates/mgo-protocol docs/reviews`,
which reports no changes.

Checks that were run: `rustfmt --edition 2024 --check` over the new module and
`git diff --check`. No Cargo command was run, so the `Cargo.lock` entry was
edited by hand and has not been verified by Cargo.

## 8. Readiness for a separately authorized heavy integration gate

The seam is ready to be compiled, formatted, and exercised under a separately
authorized heavy gate. Before such a gate, the following should be treated as
expected work rather than as a defect in this item: the first compile will
surface ordinary type and borrow errors in 5,446 lines of new Rust that were
written without a compiler, and the deterministic regressions have never been
executed. The gate should also be where the production durable store, the
authenticated mapping provider, the canonical proof implementation and the
`OutcomeUnknown` reconciliation API are designed, because each of them changes
the fail-closed behavior that this item's contract currently guarantees.

This item does not claim runtime validation, native-platform validation, or
production durability.
