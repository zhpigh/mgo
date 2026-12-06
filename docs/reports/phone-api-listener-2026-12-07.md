# Phone API listener: serving the eight closed routes to the Phase 1 harness

Date: 2026-12-07
Branch: `zhpigh/phone-api-listener`
Base: based on `c4d0726` ("Phase 1: desktop-direction harness surface"); merged as `2a1c758` ("feat(phone): serve the eight closed phone routes from a loopback listener")
Item: 154

## Summary

The daemon now ships a real, loopback-only phone API listener. Before this
change the eight `--phase1` phone routes were carried by a transport-free
dispatcher that no running daemon served; every harness call failed closed with
`backend_disconnected`. Now `mgo-daemon --backend phone` binds a socket and
serves all eight closed routes through the existing `PhoneApiDispatcher` and one
`SessionRuntime`.

The listener proves **reachability**, not device verification. No capability
status is changed, no named-device row is added, and the platform rows stay
exactly as they were. The lane is deterministic and device-free: its effect path
is the compiled `AndroidInputAdapter` over `MockAndroidTransport`.

## What was built

- `crates/mgo-daemon/src/phone_api_server.rs` (new): the listener, one
  hosted-lane authority, the JSON-lines reply encoder, and unit tests.
  - `PhoneApiServer::new()` constructs exactly one
    `SessionRuntime<PhoneLedger, PhoneAudit, PhoneJournal>` with
    `HostClaimAuthority`, `AuditService`, and `AndroidInputAdapter` over
    `MockAndroidTransport` (device `android-mock-1`). The claim ledger, audit
    sink, and fence journal are in-memory and explicitly non-durable.
  - `handle_bytes` strips one line ending, enforces the 65,536-byte request
    bound, dispatches through the existing `PhoneApiDispatcher`, and encodes
    exactly one reply line: `{"api_version":"1","outcome":{...}}` on success or
    `{"api_version":"1","error":{"code":"..."}}` on failure.
  - `serve` is an accept loop with one thread per connection; the read is
    bounded by `take(MAX + 2)` and an oversized line is answered once then the
    connection is closed rather than reinterpreting its tail.
  - The transport-free bridge in `crates/mgo-daemon/src/phone_api` is unchanged,
    so the `mock_contract.py` "transport-free bridge" static invariant still
    holds.
- `crates/mgo-daemon/src/main.rs`: `--backend phone` and `--phone-api`. The
  address is parsed with the same numeric loopback-only rule as the desktop API
  (`loopback_addr`); a non-loopback bind is refused before any socket is bound.
  The phone backend starts no legacy controller, binds no legacy TCP/HTTP
  listener, and never falls back to another authority. Default:
  `127.0.0.1:8791`.
- `crates/mgo-harness/src/phase1.rs`: WP1 commands validate the frozen request
  shape and `ProtocolVersion` locally, then fail closed with
  `unsupported_capability` and the specific `no WP1 endpoint is served` reason.
  They no longer require a phone transport, so the reason is specific rather
  than a generic `backend_disconnected`. The client transport and the MCP
  factory also refuse a non-loopback `MGO_PHONE_API_ADDR`.
  `surface_capabilities()` now reports `listener_shipped: true`,
  `wp1_endpoint_served: false`, and the eight served phone routes.
- `crates/mgo-mcp/src/phase1.rs`, `crates/mgo-cli/src/phase1.rs`: the five WP1
  tools run locally (no transport needed) and report the specific unserved
  reason; the eight phone tools still require `MGO_PHONE_API_ADDR`.
- `tests/integration/phone_api_contract.py` (new): the deterministic contract.

## Tool inventory after this change

| Tool | Served? |
|---|---|
| `mgo_phase1_capabilities` | Yes, local inventory (no I/O) |
| `mgo_phase1_claim_open`, `submit_ai`, `dispatch_next`, `emergency_fence`, `recover` | Yes, over `--backend phone` on a loopback address |
| `mgo_phase1_human_takeover`, `submit_human`, `release_human_grant` | Served, but cannot succeed in this lane: there is no phone human credential provider, so a takeover that reaches credential verification is refused with `broker_unavailable` (earlier prerequisite failures are refused with their own codes), no grant is issued, and submit/release are refused with `human_action_not_authorized` once a session is present (with no session the code is `stale_session`) |
| `mgo_phase1_negotiate`, `discover`, `session`, `observe_ui_tree`, `audit_summary` | **No.** No WP1 endpoint exists; each fails with `unsupported_capability` and `no WP1 endpoint is served` |

The skill package (`skills/mgo-device-control/SKILL.md`, `README.md`, examples)
and `docs/` now state this split. No tool is advertised as usable when it cannot
work: the five WP1 tools are marked **not served**, and the three human routes
are marked served-but-unreachable until a phone human credential provider
exists.

## Contract coverage

`tests/integration/phone_api_contract.py` runs against the real binaries on a
free loopback port:

1. **All eight routes over a real socket.** `recover` (empty runtime),
   `claim_open`, `submit_ai`, `dispatch_next` (the mock tap completes),
   `human_takeover` (served; a takeover that reaches credential verification is
   refused with `broker_unavailable` because Phase 1 has no human credential
   provider, while earlier prerequisite failures are refused with their own
   codes), `submit_human` and `release_human_grant` (daemon authority refusal
   `human_action_not_authorized` for an unknown grant once a session is present
   — with no session the code is `stale_session` — proving the request reached
   the authority), and `emergency_fence` (fenced, journaled).
2. **Closed DTO on the wire.** An unknown field, `api_version: "2"`, and a body
   over 65,536 bytes are each rejected; a rejected surface creates no claim (the
   same session/claim pair then opens successfully).
3. **Non-loopback refused.** `--phone-api 0.0.0.0:<port>` exits 2 with a
   loopback error before binding.
4. **Harness reachability.** The MCP `--phase1` surface calls each of the eight
   phone tools against the live daemon; none reports `backend_disconnected` or
   `not_sent`. The five WP1 tools report `unsupported_capability` with the
   specific reason, and `capabilities` reports 14 tools with
   `listener_shipped: true` and `wp1_endpoint_served: false`.

Unit coverage in `crates/mgo-daemon/src/phone_api_server.rs` exercises recover,
claim, dispatch, closed-DTO rejection with no authority created, and the served
human-takeover refusal. `main.rs` unit tests cover backend selection, every
rejected legacy option, the numeric-loopback rule, and the no-legacy-listener
invariant.

## Authority and privacy boundaries

- All mutations go through the one `SessionRuntime`; the listener owns no claim,
  session, lease, fence, idempotency, audit, grant, or human-credential state of
  its own.
- The lane is device-free: no ADB process, device, emulator, account, real
  credential, network service, frame, or message body. No content is persisted
  or logged.
- `human_takeover` is served but refused on the intended path: a credential
  that reaches credential verification returns `broker_unavailable`. The
  runtime checks prerequisites first and refuses an earlier failure with its own
  code. The complete set of codes it can return before the verifier is reached
  is:
  - `fence_journal_unavailable` — the fence journal refuses admission;
  - `audit_unavailable` — audit admission is denied, or an earlier audit
    failure is still sticky;
  - `invalid_request` — the request's monotonic clock regresses;
  - `stale_session` — the runtime holds no session or lease at all;
  - `human_credential_wrong_scope` — the actor class, or the credential's scope
    or validity window, does not match the session and lease;
  - `ownership_uncertain` — the claim authority is not `Available`, an earlier
    fence is still pending, or the claim has entered its safety margin or lacks
    backend exclusivity;
  - `stale_claim` — a claim is registered but no longer usable: it is absent
    for the device, it no longer matches the session's lease or is not
    cleanup-confirmed, it is not currently granted (reserved, revoked, or
    expired), or the fixed 15 s claim lease has expired.

  So `stale_session` means there is no session or lease to check, while
  `stale_claim` means the session and lease are present but the claim they name
  is stale. This is a daemon authority decision, not a transport failure, and no
  grant is created.
- `submit_human` and `release_human_grant` are served but refuse an unknown
  grant with `human_action_not_authorized` once a session is present; with no
  session present the code is `stale_session`.
- The listener is not a production transport: no caller authentication, no TLS,
  no pairing, no reconnect, no persistent authority store.

## Frozen paths and capability status

No frozen Phase 1 contract path was changed:

```
crates/mgo-core/src/phase1
crates/mgo-protocol/src/phase1
crates/mgo-core/src/peer_ports.rs
crates/mgo-protocol/test-vectors
crates/mgo-core/tests
crates/mgo-protocol/tests
crates/mgo-core/src/lib.rs
crates/mgo-core/Cargo.toml
crates/mgo-protocol/src/lib.rs
```

The root `Cargo.toml` was not edited and no workspace dependency was added. No
capability matrix row or `verified_on_named_host` row was added or changed.

## Verification

- `cargo test -p mgo-daemon --lib phone_api_server` — 3 passed.
- `cargo test -p mgo-daemon --bin mgo-daemon` — 14 passed.
- `cargo test -p mgo-harness -p mgo-mcp -p mgo-cli` — all unit suites passed.
- `python3 tests/integration/phone_api_contract.py` — passed against locally
  built binaries.
- Hosted-lane evidence: the pull request records the head SHA, the hosted
  workflow run IDs, and the summed per-target `test result:` totals, including a
  zero count of `test result: FAILED`.

### Test-count accounting

The default and `--ignored` runs are two separate invocations of the same
workspace suite, not one suite total:

- One `test` step run of the default suite: **666 passed / 0 failed / 2
  ignored**.
- The separate `--ignored` run: **2 passed / 0 failed / 0 ignored**.
- Do not add these into a single "668 passed" suite total: 668 would count the
  same two tests twice, once as ignored in the default run and once as passed in
  the `--ignored` run.

A phase1-evidence run triggered by `pull_request` checks out
`refs/pull/N/merge` (the merge candidate), not the pull-request head. Any such
run is labelled the **merge candidate**. The exact head is covered by the
`push` run and by `check.yml`'s `head-check`, which checks out the pull
request's head SHA.

No real device was used and no named-device claim is made. iPhone and HarmonyOS
remain unverified.

## Follow-ups (not in this item)

- WP1 endpoints for `negotiate`, `discover`, `session`, `observe-ui-tree`, and
  `audit-summary`. Until they exist, those five tools are honestly unserved.
- A durable claim ledger, caller authentication, and a real-device lane are
  separate work; this listener deliberately provides none of them.
