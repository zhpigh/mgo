# Hosted phone lane claim-lease renewal — 2026-12-09

Fixes the wedge reproduced in
`evidence/android-b1-takeover-and-lifetime-2026-12-08.md`: the hosted phone
lane's claim lease expired 13 s after `claim_open`, and the lane never
recovered.

## Identity

- Git HEAD: `fbc04c77088912141470e498a9bab72b9f06b0b1` (dirty worktree, branch
  `zhpigh/local-android-app-launch`).
- rustc/cargo `1.98.0`; macOS SDK `15.8.1` (24H32); Apple M1 (MacBookPro17,1).
- Device: `PDYM20` / `OP4E21`, serial `DEEILVH6XOHQH6FM`, USB, `transport_id=4`
  (taken live from `adb devices -l`).
- ADB `1.0.41`, platform-tools `37.0.1-15733141`, SHA-256
  `1811e253b21b12cbfda7201ebaf86c10e7ddcb5c606a7a81f7c82b4c429c2d3b`.
- `just check`: not run (the coordinator did not ask for it this round; the
  heavy workspace gate is not the regression lane for this change).
- No commit, push, merge or PR.

## The defect

The hosted lane is `mgo-daemon --backend phone --phone-api <loopback>`. It
binds one `SessionRuntime` over the mock Android transport. Before this change
it had **no renewal call site anywhere**: `renew_claim_lease` was called only
from `crates/mgo-daemon/src/launch_mac/phone.rs`, the local USB launch service.

The lease is issued for 15 s with a 13 s dispatch-safe window
(`ClaimAuthorityConfig::default`: `expiry_ms = 15_000`,
`safety_margin_ms = 2_000`; `validate_claim` derives
`dispatch_safe_until = issued_at + 13_000`). So the lane's session died at
second 13 and the lane was permanently wedged:

| Time | Call | Result before the fix |
|---|---|---|
| +0.0 s | `claim_open` | `claim_opened` |
| +0.0 s | `submit_ai` | `ai_admission` |
| +5.0 s | `submit_ai` | `ai_admission` |
| +10.0 s | `submit_ai` | `ai_admission` |
| +13.0 s | `submit_ai` | `ownership_uncertain` |
| +15.0 s | `submit_ai` | `stale_claim` |
| +20.0 s | `submit_ai` | `stale_claim` |
| +20.1 s | `claim_open` (same session + claim) | `device_claimed` |
| +20.1 s | `claim_open` (new session + claim) | `device_claimed` |
| +20.1 s | `recover` | `invalid_lease` |
| +20.1 s | `claim_open` (new session + claim) | `device_claimed` |

The root-cause chain was confirmed line by line and independently reproduced
by the coordinator:

1. `HostClaimAuthority::request_claim`'s same-owner branch sets
   `owner.lease.state = ClaimState::Uncertain` and
   `owner.cleanup_confirmed = false` once `validate_claim` fails
   (`crates/mgo-daemon/src/host_runtime/claim.rs:563`).
2. A later `claim_open` from **any** session or claim id hits the
   `may_replace_cleaned_claim` guard, which requires `cleanup_confirmed` and a
   state of `Revoked` or `Expired`. `Uncertain` is refused, so the request is
   `device_claimed` and the device stays claimed
   (`crates/mgo-daemon/src/host_runtime/claim.rs:574`).
3. `recover` is refused `invalid_lease`: `finish_recovery` calls
   `adapter.bind_recovery(...)` first, and
   `AndroidInputAdapter::connect_for` refuses to bind while a binding already
   exists (`crates/mgo-daemon/src/host_runtime/android.rs:97`). The recovery
   aborts before `confirm_cleanup`, so the claim is never cleaned up either
   (`crates/mgo-daemon/src/host_runtime/runtime.rs:1472`).

## The fix

Reuses the already-public `SessionRuntime::renew_claim_lease`. No new route,
no change to the eight closed routes' DTOs, no change to
`crates/mgo-core/src/phase1/` or `crates/mgo-protocol/src/phase1/`, and no
second claim/fence/grant authority. The renewal extends the **same** lease
only and never changes `claim_epoch` or `fence_epoch`.

| File | Change |
|---|---|
| `crates/mgo-daemon/src/phone_api_server.rs` | `PhoneApiServer` keeps its own `Arc<HostedLaneRuntime>` handle (the dispatcher holds the same `Arc`); new `renew_claim_lease()` and `runtime()`; a renewal ticker thread started by `serve` |
| `crates/mgo-daemon/src/host_runtime/runtime.rs` | `renew_claim_lease` now holds the runtime lock across the authority renewal, so the runtime's and the authority's copy of the lease can never disagree; new read-only accessors `claim_heartbeat_interval`, `lease_for`, `begin_authority_outage`, `revoke_claim` |

Details:

- The ticker uses the **lease's own declared heartbeat interval**
  (`heartbeat_interval_ms`, 5 s), read from the active lease, and falls back
  to 5 s before the first claim. This matches
  `crates/mgo-daemon/src/launch_mac/phone.rs`, which renews on the same
  cadence.
- A refused renewal is not fatal: the lease is left untouched and the
  existing stale/uncertain error semantics apply unchanged.
- The runtime lock fix matters because the hosted lane serves each connection
  on its own thread while the ticker runs on another. The previous
  read-then-write could let a concurrent renewal observe the authority's
  already-renewed lease, be refused as a stale copy, and leave the runtime
  holding the old one. The lock order (runtime → authority) is the one the
  rest of the runtime already uses.

### The result

The same reproduction script, against the **same** daemon binary rebuilt with
the fix, now reads:

| Time | Call | Result after the fix |
|---|---|---|
| +0.0 s | `claim_open` | `claim_opened` |
| +0.0 s | `submit_ai` | `ai_admission` |
| +5.0 s | `submit_ai` | `ai_admission` |
| +10.0 s | `submit_ai` | `ai_admission` |
| **+13.0 s** | `submit_ai` | **`ai_admission`** |
| **+15.0 s** | `submit_ai` | **`ai_admission`** |
| **+20.0 s** | `submit_ai` | **`ai_admission`** |

The lane keeps working past the original lease window.

## Regression

`CARGO_TARGET_DIR=/tmp/mgo-terrapin-target2 CARGO_BUILD_JOBS=2 cargo test -p mgo-daemon -p mgo-mirror --no-fail-fast`

| Target | Result |
|---|---|
| `mgo-daemon` lib | 94 passed / 0 failed |
| `mgo-daemon` bin | 24 passed / 0 failed |
| `mgo-daemon` `tests/hosted_lane_lease.rs` | 4 passed / 0 failed |
| `mgo-daemon` `tests/http_console.rs` | 5 passed / 0 failed |
| `mgo-mirror` lib | 35 passed / 0 failed |
| `mgo-mirror` bin | 4 passed / 0 failed |
| `mgo-mirror` `tests/loopback_chain.rs` | 4 passed / 0 failed |
| doc-tests | 1 passed / 0 failed |
| **total** | **167 passed / 0 failed** |

`cargo fmt --all -- --check`: exit 0. `git diff --check`: exit 0.
`cargo clippy -p mgo-daemon --all-targets -- -D warnings`: exit 0.
`scripts/check_skill_package.py`: verified.
`scripts/check_integration_scripts.py`: verified (integration-array=16,
behavioural-scripts=15, harness-importers=11).
`scripts/check_docs.py`: pass.

### New regression cases

In `crates/mgo-daemon/src/phone_api_server.rs` (hosted lane, unit level):

- `a_renewal_extends_the_same_lease_without_changing_any_epoch` — the renewed
  lease keeps the same claim id, claim epoch, daemon instance id, OS user id
  and OS session id; the lifetime stays exactly `expiry_ms` and never grows.
- `a_renewal_without_a_session_is_refused_and_changes_nothing` — a renewal on
  a lane with no session is refused `stale_session` and creates no lease.
- `a_refused_renewal_leaves_the_lease_untouched` — with the authority in an
  outage the renewal is refused `ownership_uncertain` and the lease keeps its
  original window, epoch and session.
- `a_renewal_is_refused_when_the_lease_is_no_longer_granted` — a revoked
  claim is refused `stale_claim` and the lease is unchanged.
- `a_renewal_never_resurrects_an_expired_lease` — a lease past its expiry is
  refused `stale_claim` and is not resurrected.
- `a_renewal_never_extends_a_lease_held_by_another_session` — another
  identity cannot take the device, and the renewal extends only the lane's
  own lease.

In `crates/mgo-daemon/tests/hosted_lane_lease.rs` (end to end, real daemon
process over a real loopback socket, mock transport, no real device):

- `the_hosted_lane_keeps_its_claim_alive_past_the_original_lease_window` —
  `submit_ai` is admitted at the 13 s dispatch-safe point, at the 15 s expiry
  and past it.
- `the_hosted_lane_still_reaches_credential_verification_after_the_lease_window`
  — the takeover route still gets past the lease check. This is the sharpest
  discriminator between a live and a dead lease: a live lease is refused
  `broker_unavailable` (a credential decision), a dead lease `stale_claim`
  (a lease decision).
- `the_hosted_lane_can_recover_and_then_claim_again` — a lane that holds no
  claim recovers and then accepts a fresh, typed claim.
- `a_refused_recover_leaves_the_hosted_lane_in_a_fail_closed_recovering_state`
  — pins the pre-existing `recover` limitation described below.

`tests/integration/hosted_lane_lease_contract.py` is the repository-resident
form of the original reproduction script. It runs the same four checks against
the real daemon binary and is registered in the `justfile` `integration`
recipe and in the evidence workflow's script array (the counts in the
workflow's machine-readable vocabulary block were updated to
`integration-array: 16`, `behavioural-scripts: 15`, `harness-importers: 11`,
and `scripts/check_integration_scripts.py` verifies them).

### The regressions genuinely discriminate

The renewal ticker was temporarily disabled and the end-to-end suite re-run.
Two of the four cases failed, exactly at the lease boundaries:

```
the_hosted_lane_keeps_its_claim_alive_past_the_original_lease_window ... FAILED
  submit_ai was refused at the 13 s dispatch-safe point:
  {"api_version":"2","error":{"code":"ownership_uncertain"}}

the_hosted_lane_still_reaches_credential_verification_after_the_lease_window ... FAILED
  left: String("stale_claim")   right: "broker_unavailable"
```

The ticker was then restored and both cases pass. The other two cases pin
behaviour that the renewal does not change, so they pass either way by
design.

## A pre-existing limitation that this change does not fix

`recover` on the hosted lane is refused `invalid_lease` whenever the lane
still holds a live claim, and it was refused that way **before** this change
as well (a freshly started lane, with a claim opened one second earlier, is
refused the same way). The cause is the adapter, not the lease:
`AndroidInputAdapter::bind_recovery` refuses to bind while a binding already
exists, so `finish_recovery` aborts before `confirm_cleanup`.

The refusal is not clean, and this is worth recording plainly: `begin_recovery`
has already put the authority into the `Recovering` state before
`finish_recovery` fails, so after a refused `recover` the lane stops admitting
AI work (`ownership_uncertain`) and it stays that way. Measured on the fixed
daemon: `recover` → `invalid_lease`, then `submit_ai` → `ownership_uncertain`,
and 16 s later still `ownership_uncertain`.

This is the shared recovery surface. Per the coordinator's instruction this
change does **not** touch it, and no proposal to make `recover` able to clean
up an `Uncertain` claim is made here. It is recorded only as the reason the
lane still cannot self-heal through `recover` today. The renewal makes the
lane survive its lease, which is the defect that was in scope; a caller that
needs to reuse a lane must still `recover` it while it holds **no** claim, or
restart the process.

## Real device

The named device (PDYM20, serial `DEEILVH6XOHQH6FM`, `transport_id=4`) was
used read-only: `claim_open`, `bridge_open`, `get_backend` and `frame_next`
only, plus a no-grant `frame_input` and a post-window `submit_ai`. No device
input was sent, no app was launched, and frame pixels were decoded in memory
only (byte length recorded, content never written to disk).

This round's change is to the **hosted** lane, so the real-device lane is
unaffected by it. The read-only harness was run against the rebuilt binary to
confirm the change did not regress it; the numbers are in the section the
coordinator receives with this report.

**The real-device human takeover was not started.** It stays at "real-device
NOT verified; fixture and unit evidence only" until the coordinator gives the
word to run it.

## Files changed in this round

| File | Change |
|---|---|
| `crates/mgo-daemon/src/phone_api_server.rs` | The runtime handle, the renewal entry point and the renewal ticker, plus 6 unit-level renewal cases |
| `crates/mgo-daemon/src/host_runtime/runtime.rs` | Atomic renewal, and the read-only accessors the tests use |
| `crates/mgo-daemon/tests/hosted_lane_lease.rs` | New end-to-end regression (4 cases) against the real daemon process |
| `tests/integration/hosted_lane_lease_contract.py` | New repository-resident contract script (the original reproduction, rewritten as assertions) |
| `justfile` | The new contract script added to the `integration` recipe |
| `.github/workflows/phase1-evidence.yml` | The new script added to the integration array, and the header chain and counts updated |

`crates/mgo-core/src/phase1/` and `crates/mgo-protocol/src/phase1/` are
untouched. `crates/mgo-backend-android/src/**` and `crates/mgo-mirror/**` were
not touched in this round.
