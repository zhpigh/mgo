# Android B1 real-device: service lifetime, claim-lease renewal and the human takeover route — 2026-12-08

## Identity

- Git HEAD: `fbc04c77088912141470e498a9bab72b9f06b0b1` (dirty worktree, branch `zhpigh/local-android-app-launch`).
- rustc/cargo `1.98.0`; macOS SDK `15.8.1` (24H32); Apple M1 (MacBookPro17,1).
- ADB `1.0.41`, platform-tools `37.0.1-15733141`, SHA-256 `1811e253b21b12cbfda7201ebaf86c10e7ddcb5c606a7a81f7c82b4c429c2d3b`.
- Device: `PDYM20` / `OP4E21`, serial `DEEILVH6XOHQH6FM`, USB, `transport_id=4` at run time (taken live from `adb devices -l`, never hard-coded).
- Phone screen: 1080x2400, 480 dpi. Host display asleep during part of the run (device `mWakefulness=Asleep`).
- `just check`: not run. No commit, push or merge.

## Defects found and fixed in this task

Four real defects, all reproduced before the fix.

### 1. The service died with the one-shot AI launch window

`launch_mac/phone.rs` set `until = now + 12s` and the stdio loop returned
`DeadlineExceeded` at `until`; `main.rs` then `exit(2)`, killing the HTTP bridge
thread with it. The mirror window lost the bridge mid-session and its first
`frame_next` after `bridge_open` returned 0 bytes.

**Fix (already present in the worktree):** the stdio service loop no longer exits
at `until`; it ends on stdin EOF or a socket error. At `until` a still-pending AI
launch is emergency-fenced, matching the former exit-path fence. `SubmitAi`,
`Consent::obtain` and `UsbLaunch::prepare` stay bounded by `until`, so the 12 s
AI authorization window is unchanged.

### 2. Two self-deadlocks on the human input path

`Adapter::dispatch_human` (`crates/mgo-daemon/src/launch_mac.rs`) held a
`std::sync::Mutex` guard across the `dispatch_input` callback, which re-locks the
same mutex on the same thread. The takeover fixture hung for 60 s+ on every run.

- The `binding` guard (formerly line 609) stayed alive for the whole function
  while the delivery closure took `self.binding.lock()` again.
- The `human_source` `if let` scrutinee temporary guard stayed alive across the
  whole `if`/`else`, so the `else` branch (the mirror path, which has no earlier
  AI launch) deadlocked writing `human_source` on the same mutex.

Stack evidence (`sample`): `dispatch_input` -> authorized closure ->
`self.binding.lock()` -> `__psynch_mutexwait`, with the outer frame already
holding the same lock.

**Fix:** clone the four bound identity values out of `binding` and drop the guard
immediately; take the `human_source` clone out of the lock before branching and
never hold a `human_source` or `frame_provider` guard across `dispatch_input`.
The device/session/claim/fence/grant re-checks are unchanged.

### 3. The claim lease expired and was never renewed

`ClaimAuthorityConfig::default` is `expiry_ms = 15_000`, `safety_margin_ms = 2_000`,
`heartbeat_interval_ms = 5_000`. `mgo_core::phase1::claim::validate_claim` derives
`dispatch_safe_until = issued_at + 13_000` and refuses `now >= dispatch_safe_until`.
`HostClaimAuthority::validate_current` takes the same path.

The heartbeat interval was only ever written into the lease: the repository had
**no renewal implementation anywhere**. So the phone lane's claim silently died
13 s after `claim_open`, and every takeover after that failed
(`ownership_uncertain`, then `stale_claim`) even though the service and the
frames were still healthy.

**Fix (authorized as filling a declared-contract gap; Phase 1 contract untouched):**

- `crates/mgo-daemon/src/host_runtime/claim.rs`: new `HostClaimAuthority::renew_lease`.
  It extends the same lease only — `claim_id`, `claim_epoch`, `fence_epoch`,
  `daemon_instance_id`, `os_user_id` and `os_session_id` are unchanged, and no new
  claim, fence or grant is created. `issued_at` and `expires_at` slide together so
  the lifetime stays exactly `expiry_ms` and can never grow. It refuses unless the
  authority status is `Available`, the lease is still `Granted`, cleanup is
  confirmed and the lease has not already expired; an expired lease is never
  resurrected, and outage, recovery, handoff and revoked claims are all refused.
- `crates/mgo-daemon/src/host_runtime/runtime.rs`: new `renew_claim_lease`, which
  keeps the runtime's copy of the same lease in step with the authority's.
- `crates/mgo-daemon/src/launch_mac/phone.rs`: the service loop renews every 5 s.

No change to `crates/mgo-core/src/phase1/`, `crates/mgo-protocol/src/phase1/`, the
wire protocol, or any grant/fence/claim type.

### 4. The mirror client timed out before the daemon's presence wait ended

The client budget was **shorter** than the daemon's own wait. `LoopbackRpc`
used a hard-coded 5 s connect/read/write timeout for every request. The daemon
asks the OS for one biometric confirmation and waits up to 8 s for it
(`crates/mgo-daemon/src/launch_presence.m`,
`LAPolicyDeviceOwnerAuthenticationWithBiometrics`), and the takeover
request-scoped presence window is 12 s
(`crates/mgo-daemon/src/launch_mac.rs`, `TAKEOVER_PRESENCE_WINDOW`).

So a human who touched between second 5 and second 8 was **accepted** by the
daemon — the daemon minted the grant and fenced AI — while the client had
already read-timed-out. The human saw "pressed and nothing happened" while the
server state had already changed. The 20 s client timeout in the real-device
harness could not prove the product path works, because the harness client is
not the product client.

**Fix (product path, `crates/mgo-mirror/src/lib.rs`):**

- `MirrorRpc` gained `call_with_timeout(request, timeout)`. The default
  implementation delegates to `call`, so an existing implementation keeps the
  ordinary short timeout.
- `LoopbackRpc` overrides it; the connect, read and write budgets all come
  from the caller-supplied duration. The ordinary 5 s budget was **not**
  raised: `frame_next` and `frame_input` keep short timeouts and still fail
  fast.
- `request_takeover` uses `TAKEOVER_RPC_TIMEOUT_SECS = 15`, a constant that
  exceeds the 12 s takeover presence window with margin. The invariant
  **"the client budget must be larger than the daemon's presence wait budget"**
  is enforced by a compile-time assertion, not only by a comment:
  ```rust
  const _: () = assert!(
      TAKEOVER_RPC_TIMEOUT_SECS >= 15 && TAKEOVER_RPC_TIMEOUT_SECS > DEFAULT_RPC_TIMEOUT_SECS,
      "the client takeover budget must exceed the daemon's 12 s takeover presence window"
  );
  ```
- The `malformed HTTP response: {len} bytes, head {...}` diagnostic is
  unchanged.

The daemon-side presence determination was not relaxed, system biometrics were
not bypassed, and a passcode is never accepted in place of biometrics
anywhere.

## Regression (isolated target, `CARGO_BUILD_JOBS=2`)

`CARGO_TARGET_DIR=/tmp/mgo-terrapin-target2 cargo test -p mgo-daemon -p mgo-mirror --no-fail-fast`

The first isolated build directory (`/tmp/mgo-terrapin-target`) was deleted
mid-task by another session that mistook it for its own scratch build dir. No
source, Git state, evidence or workspace target was affected, but the build had
to be repeated from scratch in a new isolated target directory. The numbers
below are from the **rebuilt** tree, not the deleted one.

| Target | Result |
|---|---|
| `mgo-daemon` lib | 88 passed / 0 failed |
| `mgo-daemon` bin | 24 passed / 0 failed |
| `mgo-daemon` `tests/http_console.rs` | 5 passed / 0 failed |
| `mgo-mirror` lib | 35 passed / 0 failed |
| `mgo-mirror` bin | 4 passed / 0 failed |
| `mgo-mirror` `tests/loopback_chain.rs` | 4 passed / 0 failed |
| doc-tests | 1 passed / 0 failed |
| **total** | **161 passed / 0 failed** |

`cargo fmt --all -- --check`: exit 0. `git diff --check`: exit 0.

The run above was repeated after the mirror changes were formatted, from the
same isolated target directory. One earlier run reported `--bin mgo-daemon` as a
failed target without a failure line in the captured output; the target was
re-run 4 further times and passed 24/24 every time, and the full suite passes
161/161. No flaky test has been observed since.

### New regression cases for the client budget inversion

In `crates/mgo-mirror/src/lib.rs`:

- `takeover_that_is_not_accepted_is_an_invalid_response` — a daemon reply of
  `ok` with `takeover != "accepted"` is `InvalidResponse`.
- `accepted_takeover_rebinds_to_the_new_fence_and_grant` — the post-takeover
  binding carries a genuinely different `fence_epoch` (9 → 10) and a different
  `grant_id` (`grant-1` → `grant-2`).
- `only_the_presence_waiting_request_uses_the_long_budget` — asserts the exact
  six-call order (`bridge_open`, `frame_next`, takeover, rebind `bridge_open`,
  `frame_next`, `frame_input`), that the takeover call carries the 15 s budget,
  and that **every other** call carries the 5 s budget. This is the
  regression guard for the invariant itself.
- `a_malformed_http_response_reports_its_length_and_head` — locks the
  information content of the `malformed HTTP response: {len} bytes, head
  {...}` diagnostic.

In `crates/mgo-mirror/tests/loopback_chain.rs`:

- `takeover_survives_a_daemon_slower_than_the_ordinary_request_budget` — the
  **product path**: a real `LoopbackRpc` against a local HTTP endpoint that
  delays 6 s (longer than the ordinary 5 s budget, shorter than the 15 s
  takeover budget) before answering `human_takeover`. The takeover succeeds.
  The delay is scoped to the `human_takeover` op only, because the real daemon
  answers every other route immediately.

This test was checked against a build with `TAKEOVER_RPC_TIMEOUT_SECS = 5`:
it fails there and passes at 15, so it genuinely guards the fix rather than
passing vacuously. The delay is an injectable parameter of the test endpoint,
but the assertion is on the product client's real timeout path, not on the
parameter.

In `crates/mgo-mirror/src/bin/mgo-mirror-window.rs`:

- `a_non_loopback_daemon_address_is_refused`
- `a_missing_device_or_session_is_refused`
- `an_unknown_flag_is_refused`
- `a_loopback_daemon_with_device_and_session_is_accepted`

In `crates/mgo-mirror/src/native_surface/tests.rs`:

- `the_surfaces_takeover_request_uses_the_long_budget` — the surface layer
  carries the long budget on the takeover request.

New regression cases, all in `crates/mgo-daemon/src/host_runtime/tests.rs`:

- `lease_renewal_extends_the_same_lease_without_changing_claim_or_fence_epoch`
- `lease_renewal_refuses_an_expired_lease`
- `lease_renewal_refuses_during_outage_and_recovery`
- `lease_renewal_refuses_a_claim_owned_by_another_session`
- `lease_renewal_refuses_a_revoked_claim`
- `takeover_succeeds_past_the_original_lease_window_after_a_renewal`
- `lease_renewal_refuses_a_lease_held_by_another_session`
- `lease_renewal_never_changes_the_original_lease_or_grows_its_lifetime`

`takeover_succeeds_past_the_original_lease_window_after_a_renewal` was checked
against a build with the renewal disabled: it fails there, so it genuinely guards
the fix rather than passing vacuously.

The takeover fixture `launch_mac::tests::wire::browser_takeover_issues_limited_grant_and_rebinds_human_input`
went from hanging for 60 s+ to passing in 0.31 s. Its AI-submit assertion now
submits with the **current** post-takeover fence, so the refusal proves grant
exclusivity (`human_action_not_authorized`) rather than a stale fence.

### Renewal boundaries, checked one by one

The renewal takes the caller's own copy of the lease and refuses unless it is
still exactly the active lease, so it can never extend a lease another session
now holds.

| Boundary | Behaviour | Case |
|---|---|---|
| Authority not available (`begin_outage` / `begin_recovery`) | refused, `ownership_uncertain`; the lease is untouched | `lease_renewal_refuses_during_outage_and_recovery` |
| Lease state is not `Granted` (revoked) | refused, `stale_claim` — the same code the contract reports for a revoked claim | `lease_renewal_refuses_a_revoked_claim` |
| Cleanup not confirmed | refused, `stale_claim` | covered by the identity/cleanup guard in `renew_lease` |
| Lease already expired (`now >= expires_at`) | refused, `stale_claim`; the lease is never resurrected | `lease_renewal_refuses_an_expired_lease` |
| Another session holds the claim for the device | refused, `stale_claim`; the original lease is unchanged | `lease_renewal_refuses_a_lease_held_by_another_session`, `lease_renewal_refuses_a_claim_owned_by_another_session` |
| Total lifetime must not exceed `expiry_ms` | `issued_at` and `expires_at` slide together, so the lifetime stays exactly 15 000 ms | `lease_renewal_never_changes_the_original_lease_or_grows_its_lifetime` |
| `claim_epoch` / `fence_epoch` must not change | unchanged by the renewal | `lease_renewal_extends_the_same_lease_without_changing_claim_or_fence_epoch` |

`crates/mgo-core/src/phase1/`, `crates/mgo-protocol/src/phase1/` and the wire
protocol are untouched; no grant, fence or claim type was added.

## Real-device run

Harness: `python3 -I /tmp/mgo-window-harness/harness2.py /tmp/mgo-terrapin-target2/debug/mgo-daemon`
(rebuilt binary; the run below is the post-rebuild one)
Read-only throughout: `claim_open`, `bridge_open`, `get_backend`, `frame_next`
every ~0.5 s, a no-grant `frame_input` at 13 s and at 41 s, and one `submit_ai`
after the 12 s window. Frame pixels were decoded in memory only (byte length
recorded, content never written to disk). No device input. No app launch.

| Time | Check | Result |
|---|---|---|
| 0.82 s | HTTP bridge bound, `get_backend` 200 | pass |
| 1.84 / 5.85 / 11.86 s | `get_backend` 200, process alive | pass |
| 13 s | `frame_input` with no grant | refused `human_action_not_authorized`; `device_input_sent=false` |
| 13 s | `submit_ai` after the launch window | refused `deadline_exceeded` |
| 41 s | `frame_input` with no grant | refused `human_action_not_authorized`; `device_input_sent=false` |
| 45.8 s | process still alive, `get_backend` 200 count 38 | pass |
| 45.8 s | continuous frames | 38 frames, `sequence` 1..38 strictly increasing |
| 45.8 s | last frame | 15 580 pixel bytes decoded in memory, never persisted |
| after stdin close | daemon exit | exit code `0` |

So the service outlives the 12 s AI window by more than 3x on the named device,
the mirror window keeps pulling increasing frames for the whole run, and the
12 s authorization window is still closed to `SubmitAi` and to unbound input.

## Human takeover on the named device — reached the presence gate, not yet accepted

The takeover route itself is now reachable and correct, and the previous
`ownership_uncertain` / `stale_claim` wall is gone: the daemon mints the
credential, arms a request-scoped 12 s presence window, and asks the OS.

`human_takeover` returns HTTP 200 with `human_credential_invalid` after the
8 s `LocalAuthentication` window when no human answers. A screen capture during
the request confirms the real system prompt appears on the host, with the
daemon's own reason string:

> mgo-daemon
> "mgo-daemon" 正在尝试 Stop the queued AI launch and take control without
> launching any app.
> 使用触控 ID 以允许此次操作。

This is the designed presence gate (`crates/mgo-daemon/src/launch_presence.m`,
`LAPolicyDeviceOwnerAuthenticationWithBiometrics`, 8 s wait, no passcode
fallback, no reuse of a previous unlock). It was **not** bypassed and no
credential or grant was fabricated.

**Status of this acceptance item: real-device takeover NOT verified; fixture and
unit evidence only.** The specific missing step is one human Touch ID
confirmation on the host Mac. The fixture
(`browser_takeover_issues_limited_grant_and_rebinds_human_input`) and the unit
case (`takeover_succeeds_past_the_original_lease_window_after_a_renewal`) show
the accepted path, the grant, the rebind and the accepted `frame_input` against
the fake ADB, but on the named device the flow has only been observed up to the
presence gate and its correct refusal.

The named-device run still needs, in order:

1. a human completing the Touch ID confirmation;
2. `human_takeover` returning `accepted` with scope `tap`/`swipe`/`release`;
3. a fresh `bridge_open` yielding the new fence and grant;
4. one `frame_input` carrying the newest frame's `sequence` / `credit_generation`
   / `transform_generation`, asserting the phone received the tap on a blank
   desktop area and `device_input_sent=true`;
5. `SubmitAi` and `DispatchNext` refused with `human_action_not_authorized`
   after the takeover.

Remaining gap, stated plainly: the named-device takeover is "reached the
presence gate and was correctly refused", not "accepted".

## Hosted phone lane: the claim lease expires and the lane never recovers

This is the reproduction-only item. **No shared surface was changed** for it:
no new route, no DTO change, no contract-directory change, and
`crates/mgo-daemon/src/host_runtime/claim.rs` was not touched for this item.

The hosted lane is `mgo-daemon --backend phone --phone-api <loopback>`, which
binds one `SessionRuntime` over the mock Android transport. It has **no
renewal call site at all** — `renew_claim_lease` is called only from
`crates/mgo-daemon/src/launch_mac/phone.rs`, the local USB launch service.

Reproduction (script `/tmp/mgo-hosted-repro/list_c_final.py`, one local daemon
on `127.0.0.1:8799`, mock transport, no real device and no device input):

| Time | Call | Result |
|---|---|---|
| +0.0 s | `claim_open` | `claim_opened` |
| +0.0 s | `submit_ai` | `ai_admission` |
| +5.0 s | `submit_ai` | `ai_admission` |
| +10.0 s | `submit_ai` | `ai_admission` |
| +13.0 s | `submit_ai` | **`ownership_uncertain`** |
| +15.0 s | `submit_ai` | **`stale_claim`** |
| +20.0 s | `submit_ai` | `stale_claim` |
| +20.1 s | `claim_open` (same session + claim) | **`device_claimed`** |
| +20.1 s | `claim_open` (new session + claim) | **`device_claimed`** |
| +20.1 s | `recover` | **`invalid_lease`** |
| +20.1 s | `claim_open` (new session + claim) | `device_claimed` |

The 13 s / 15 s boundaries match the contract exactly:
`ClaimAuthorityConfig::default` is `expiry_ms = 15_000`,
`safety_margin_ms = 2_000`, and `validate_claim` derives
`dispatch_safe_until = issued_at + 13_000` (the `ownership_uncertain`
boundary) and `expires_at = issued_at + 15_000` (the `stale_claim` boundary).

**The lane does not self-recover.** The mechanism, from the source:

1. `HostClaimAuthority::request_claim` finds an existing owner for the device.
   The `same_owner` branch only applies while the lease is still valid; once
   `validate_claim` fails, that branch sets
   `owner.lease.state = ClaimState::Uncertain` and `owner.cleanup_confirmed = false`,
   then returns `ownership_uncertain`
   (`crates/mgo-daemon/src/host_runtime/claim.rs:563`).
2. A later `claim_open` — from any session, with any claim id — hits the
   `may_replace_cleaned_claim` guard, which requires
   `cleanup_confirmed && matches!(state, Revoked | Expired)`. The state is
   `Uncertain` and cleanup is unconfirmed, so the request is refused with
   `device_claimed`. The device stays claimed.
3. `recover` is refused with `invalid_lease`. `finish_recovery` calls
   `adapter.bind_recovery(...)`, and `AndroidInputAdapter::connect_for`
   refuses with `InvalidLease` when a binding is already present
   (`crates/mgo-daemon/src/host_runtime/android.rs:97`). The recovery aborts
   before `confirm_cleanup`, so the claim is never cleaned up either.

Net effect: on the hosted lane, **a session older than 13 s is permanently
wedged**. The daemon is still alive and answers `get_backend`, but no AI
action, no takeover and no re-claim can proceed, and the only way out is
restarting the daemon process.

This is the same missing renewal as defect 3, on the lane that has no renewal
call site. The local USB launch lane renews every 5 s and is unaffected; the
hosted lane is.

### Minimal fix proposal (for approval; not implemented)

Reuse the public `SessionRuntime::renew_claim_lease` that this task already
added. No new route, no DTO change, no change to
`crates/mgo-core/src/phase1/` or `crates/mgo-protocol/src/phase1/`, and no
second claim/fence/grant authority:

- `crates/mgo-daemon/src/phone_api_server.rs`: keep the `Arc<SessionRuntime>`
  reachable from the serving path and renew the same lease on the same
  heartbeat interval the lease already declares (`heartbeat_interval_ms =
  5_000`), exactly as `crates/mgo-daemon/src/launch_mac/phone.rs:553` does.
  A refused renewal leaves the lease untouched and the existing
  stale/uncertain error semantics apply.
- The renewal must not be self-minting: it extends the same lease only, never
  changes `claim_epoch` or `fence_epoch`, and never creates a claim, fence or
  grant. Those boundaries are already enforced by `HostClaimAuthority::renew_lease`
  and covered by the eight renewal regression cases listed above.

A second, independent option — making `recover` able to clean up an
`Uncertain` claim — would touch the shared recovery surface and is **not**
proposed here; it is recorded only as the reason the lane cannot currently
self-heal.

## Documentation wording (hosted lane vs. local USB launch lane)

Two files changed, both wording only:

- `skills/mgo-device-control/SKILL.md`
- `examples/scripts/submit-human-operation.md`

The pre-existing statement about the hosted lane is **unchanged and still
true**: the hosted lane wires `NoHumanCredentialProvider`, so every
`human_takeover` that reaches credential verification is refused with
`broker_unavailable`, no grant is ever issued there, and `submit_human` /
`release_human_grant` can only be refused.

Added alongside it, as a separate statement about a **separate entry point**:
the local USB launch lane
(`mgo-daemon --backend phone --stdio --launch local-usb --usb-pin SERIAL
TRANSPORT_ID`) does request a real system biometric presence for a takeover,
and can issue a limited human grant once that presence is confirmed. Its
wording is capped at **"implemented, verified at fixture and unit level,
real-device end-to-end NOT verified"**, which stays in place until the
real-device run completes.

No password, passcode, credential or key appears in either document.

## Files changed in this task

| File | Change |
|---|---|
| `crates/mgo-daemon/src/launch_mac.rs` | Two self-deadlock fixes in `Adapter::dispatch_human`; request-scoped `TakeoverBroker` presence window |
| `crates/mgo-daemon/src/launch_mac/phone.rs` | Service lifetime separated from the 12 s AI window; 5 s lease renewal in the service loop |
| `crates/mgo-daemon/src/host_runtime/claim.rs` | New `HostClaimAuthority::renew_lease` (same lease only, no epoch change) |
| `crates/mgo-daemon/src/host_runtime/runtime.rs` | New `SessionRuntime::renew_claim_lease` |
| `crates/mgo-daemon/src/host_runtime/tests.rs` | 8 renewal regression cases |
| `crates/mgo-daemon/src/launch_mac/tests/wire.rs` | Takeover fixture now submits AI with the post-takeover fence |
| `crates/mgo-mirror/src/lib.rs` | Per-call timeout seam, 15 s takeover budget, compile-time invariant, 4 new tests |
| `crates/mgo-mirror/src/bin/mgo-mirror-window.rs` | 4 `parse_args` boundary tests |
| `crates/mgo-mirror/src/native_surface/tests.rs` | Surface-level takeover budget assertion |
| `crates/mgo-mirror/tests/support/fake_daemon.rs` | `DelayedDaemon` (delay scoped to `human_takeover`) |
| `crates/mgo-mirror/tests/loopback_chain.rs` | Product-path delayed-endpoint takeover test |
| `skills/mgo-device-control/SKILL.md` | Hosted-lane vs. local USB launch lane wording |
| `examples/scripts/submit-human-operation.md` | Same wording |
| `evidence/android-b1-takeover-and-lifetime-2026-12-08.md` | This file |

`crates/mgo-core/src/phase1/`, `crates/mgo-protocol/src/phase1/` and the wire
protocol are untouched. No commit, push or merge was made.

## Honest record of the build-directory deletion

The first isolated build directory (`/tmp/mgo-terrapin-target`) was deleted
mid-task by another session that mistook it for its own scratch build dir. No
source, Git state, evidence or workspace target was affected, but the build had
to be repeated from scratch in a new isolated target directory
(`/tmp/mgo-terrapin-target2`). The numbers above are from the **rebuilt** tree.
No implementation was changed because of the deletion.

## One earlier regression run reported a failed target without a failure line

In one captured run, `cargo test -p mgo-daemon -p mgo-mirror --no-fail-fast`
ended with `error: 1 target failed: -p mgo-daemon --bin mgo-daemon` while the
captured output contained no failure line and the target's own result line was
missing. The target was re-run 4 times and passed 24/24 every time, and the
full suite passes 161/161 on repeat. The cause was not identified. It is
recorded here rather than hidden.

