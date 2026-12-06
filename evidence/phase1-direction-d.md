# Direction D end-to-end: phone → paired computer → desktop apps (2026-12-06)

## Provenance

- Repository: `https://github.com/zhpigh/mgo`
- Branch: `zhpigh/phase1-direction-d`
- Integration base head: `f0ba58f4738f3b1af79a9e5a512dde99ee9ff564`
  (`zhpigh/phase1-integrated-all`, "give the observation crate its first
  deterministic regressions")
- Tested code head (exact SHA): `f19e33aa672a938b1281421078b90c597ce9c16f`
  (the two Direction-D commits on that base)
- Task / dispatch: `task_1a169403e8cb` / `ctx_d37636c9919f`
- Worker Orca session: `e1ebdb06-8a00-4828-bf15-6bd69a957fbf`
- Coordinator Orca session: `49652833-756d-40b6-818b-29e2d82ac751`
- Evidence run (full workspace log, test-by-test):
  <https://github.com/zhpigh/mgo/actions/runs/47651605251>
- `just check` run: <https://github.com/zhpigh/mgo/actions/runs/47651605213>
- This evidence file is a documentation-only delta on top of `f19e33a`; the
  code and tests it describes are byte-identical to `f19e33a`.

## What was added

`crates/mgo-integration/src/direction_d_tests.rs` (new, 1086 lines), registered
from `crates/mgo-integration/src/lib.rs` as `#[cfg(test)] mod direction_d_tests;`.
No dependency was added to `crates/mgo-integration/Cargo.toml`; every crate used
was already a listed dependency.

The module contains one integration harness and seven `#[test]` functions. The
main flow is not hand-assembled from frozen structs alone; it uses:

- the real `mgo_peer::session::PeerBridge` host bridge with the public
  `FakeTransport` / `MockCrypto` / `SecureChannel` mock transport;
- the real `mgo_phone_runtime::peer_integration::PeerIntegration` pairing,
  authentication, negotiation and sealed proof round-trips;
- the real `CanonicalDesktopPeerBridgeBinding::issue_remote_lease`, backed by
  the real `DesktopAuthorityRuntime` and `MockDesktopAuthorityStore`;
- the real `DesktopAuthorityRuntime::authorize_remote_request`, `input`,
  `fence`, `human_takeover` and `snapshot` public API;
- the real `DesktopInputAdapter` trait, implemented by an in-memory recording
  adapter (the same pattern as the daemon's own test adapter), so no OS input
  and no host pointer/keyboard path is used;
- the frozen `mgo-conformance` harness and the frozen
  `vectors/12-remote-lease-fence.json` vector, plus `mgo-peer`'s existing mock
  transport/pairing surfaces.

## Direction-D properties and executed results

| # | Required property | Test | Result on `f19e33a` |
|---|---|---|---|
| — | Phone action crosses the peer bridge and lands on the desktop authority in one flow | `direction_d_tests::direction_d_phone_action_crosses_peer_bridge_to_desktop_authority` | pass |
| 1 | Remote lease required: missing or unknown `remote_lease_id` rejected before the adapter is touched | `direction_d_tests::direction_d_remote_lease_is_required_before_the_adapter` | pass |
| 2 | Fenced desktop session stops the phone's next action; adapter receives nothing | `direction_d_tests::direction_d_fenced_desktop_session_stops_remote_action` | pass |
| 3 | Desktop-side human takeover wins immediately; phone cannot out-run it | `direction_d_tests::direction_d_desktop_human_takeover_beats_the_phone` | pass |
| 4 | Phone-side human priority honoured and audited with frozen actor classes | `direction_d_tests::direction_d_phone_human_priority_is_audited_as_human` | pass |
| 5 | No second authority: one claim-free live session, one dispatch, one idempotency record and one receipt on the desktop side; no phone-side claim/lease/fence ledger | `direction_d_tests::direction_d_has_no_second_authority` | pass |
| — | Transport bindings and conformance surfaces remain the frozen mock ones | `direction_d_tests::direction_d_transport_and_conformance_are_frozen_mock_surfaces` | pass |

## Hosted command results for `f19e33a`

Toolchain recorded by the evidence job:

- rustc `1.100.1 (20ddd0171 2026-11-25)`
- cargo `1.100.1 (3acc79c0c 2026-11-05)`
- runner: `ubuntu-latest`, `CARGO_BUILD_JOBS=2`, `RUST_TEST_THREADS=2`

Commands actually run by the hosted workflows (no heavy command was run
locally in this workspace):

```sh
cargo fmt --all -- --check
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace --no-fail-fast -- --test-threads=2
cargo test --workspace --no-fail-fast -- --ignored --test-threads=2
# plus the repository integration scripts and `just check`
```

Outcomes:

- formatting: pass.
- clippy with `-D warnings`: pass. It emitted one pre-existing,
  workspace-manifest-only warning, `unused workspace dependency
  mgo-desktop-host` at `Cargo.toml:42`; it is not a Rust lint and this change
  does not touch the manifest.
- workspace tests: **349 passed, 0 failed, 0 ignored**.
- all 7 direction-D tests passed; all 14 tests in `mgo-integration` passed.
- ignored-test selection: 0 selected/failed.
- integration scripts: all pass except `tests/integration/cli_contract.py`,
  which fails pre-existing on the integration base and previous heads (see
  below). The failing script is the only reason either hosted workflow is red;
  formatting, clippy, every Rust test and all other integration/preflight
  scripts pass.

Per-crate counts from the evidence log (`[crate] passed/failed`):

| Crate | Passed | Failed |
|---|---:|---:|
| mgo-backend-android | 10 | 0 |
| mgo-backend-harmonyos | 3 | 0 |
| mgo-backend-ios | 2 | 0 |
| mgo-backend-linux | 6 | 0 |
| mgo-backend-macos | 5 | 0 |
| mgo-backend-windows | 6 | 0 |
| mgo-cli | 6 | 0 |
| mgo-client | 1 | 0 |
| mgo-conformance | 47 | 0 |
| mgo-core | 11 | 0 |
| mgo-daemon | 96 | 0 |
| mgo-desktop-host | 3 | 0 |
| mgo-harness | 3 | 0 |
| mgo-integration | 14 | 0 |
| mgo-mcp | 8 | 0 |
| mgo-observation | 59 | 0 |
| mgo-peer | 34 | 0 |
| mgo-phone-runtime | 25 | 0 |
| mgo-protocol | 10 | 0 |
| **Total** | **349** | **0** |

## Pre-existing failure outside this change

Both hosted workflows are red only because one integration script times out;
it is unrelated to Direction D and outside this change's files:

- `tests/integration/cli_contract.py:222` (inside `main`) calls `run_cli`,
  whose `subprocess.run` at `tests/integration/cli_contract.py:21` raises
  `subprocess.TimeoutExpired` after the 7-second timeout for:
  `mgo-cli --addr 127.0.0.1:<port> tap 1 1 <id> 201 202 1000`.

The same timeout occurs on the unmodified integration base and the previous
base:

- base `f0ba58f`: <https://github.com/zhpigh/mgo/actions/runs/47651560904> (same timeout)
- base `3da5076`: <https://github.com/zhpigh/mgo/actions/runs/47651176682>
- base `0bb376d`: <https://github.com/zhpigh/mgo/actions/runs/47650518963>

That script has also been red on every earlier head checked, though the
specific assertion differed: on `6d12f5f` it failed at
`tests/integration/cli_contract.py:205` with
`AssertionError: daemon transport failed: Resource temporarily unavailable
(os error 11)` (<https://github.com/zhpigh/mgo/actions/runs/47650366804>).

All Rust tests pass on those base heads (base `3da5076`: 282 passed, 0
failed; base `f0ba58f`: 342 passed, 0 failed), and the two earlier `mgo-desktop-host` failures
(`tests.rs:348` `LedgerUnavailable` vs `StaleSession`; `tests.rs:416`
`Authority(OwnershipUncertain)`) were resolved by integration head `3da5076`
("scope ownership admission per lineage and refresh the revision"), which is
the base of this rebase. The remaining fix belongs to the CLI/integration-script
owner: either make the `tap` call complete inside 7 seconds or raise that
script's bounded timeout. This task did not alter the script, the CLI or any
timeout.

## Frozen-surface verification

```sh
git diff --name-only e526ac3a227ac710c47093f28547139b37b05a07 -- crates/mgo-core crates/mgo-protocol
```

Output: empty (verified before staging and again before the final report). The
branch changes only:

```text
crates/mgo-integration/src/direction_d_tests.rs
crates/mgo-integration/src/lib.rs
```

The conformance test parses the frozen
`crates/mgo-conformance/vectors/12-remote-lease-fence.json` and asserts its
suite, mock marker, the ten `connected_computer` / `mobile_embedded` cases and
the `computer_daemon_dispatch_allowed` sole-authority rule; it also runs
`Harness::default().run_suite()` and asserts the two Direction-D check ids
(`remote.desktop_authority_and_wp4b_endpoint`,
`remote.lease_fence_and_reconnect`) pass, and that fixture
`computer-daemon-paired-alpha` has direction `ConnectedComputer`.

## Limitations and honest capability boundary

- Everything here is a deterministic mock/sandbox contract. No real phone, real
  transport, paired computer, real desktop app, OS input path, user session,
  device, simulator or external service was used.
- The desktop adapter is an in-memory recording implementation of the real
  `DesktopInputAdapter` trait, matching the daemon's own test adapter. It is not
  a platform backend and performs no input.
- The frozen peer contract maps a remote principal to an AI actor class on the
  desktop side. Therefore a phone-originated action can never be
  `HumanBrokerVerified` at the desktop; property 4 is proven in two honest
  halves: the phone's `MobileClient::human_priority()` path
  (`crates/mgo-peer/src/mobile_client/mod.rs:85`) drives the phone-local
  fenced/human-priority state and revokes the phone's remote lease, while a
  broker-verified local desktop `human_takeover` wins immediately and an
  AI-class takeover is refused with `HumanActionNotAuthorized`. This is not a
  claim that the phone can self-attest a human action.
- No L2+ capability is claimed. iPhone/HarmonyOS remain unverified, and no
  named-device evidence exists for this change.
- The pre-existing `tests/integration/cli_contract.py` timeout means the
  repository-wide hosted gate is red on this head, as it is on the integration
  base; every Rust test and the direction-D tests themselves are green.
