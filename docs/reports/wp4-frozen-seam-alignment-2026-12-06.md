# WP4 frozen-seam source alignment handoff

Date: 2026-12-06
Workspace: `/Users/zhanping/orca/workspaces/mgo/naga`
Task: `task_905251b1c0ac`
Dispatch: `ctx_ab89552046a6`
Worker session: `91e72d2e-c2f6-4f88-9798-e8e63f45657c`
Coordinator session: `49652833-756d-40b6-818b-29e2d82ac751`

## Disposition

WP4 phone-resident runtime source and consumed-snapshot evidence are aligned to
frozen WP1 and the final frozen-seam WP4b handoff at the source/contract level.
The WP4 peer adapter now exposes the final 21-method `PeerBridgePort` surface and
uses frozen WP1 request, reply, audit, lease, transfer, and error types directly.

This is **not** a Cargo build/test/clippy result, an integrated-runtime approval,
a transport approval, or device capability evidence. Item 100 remains incomplete
and is not marked done. Only WP4 files were edited. WP1, WP2, WP3, WP4b, WP5,
WP10, architecture, UI, CI, and sibling workspaces were not edited. No device,
credential, network, native API, or external-service behavior was accessed or
added. No commit, push, PR, merge, release, cleanup, or deletion was performed.

## Frozen inputs verified read-only

### WP1

| Artifact | SHA-256 |
|---|---|
| Exact file-set manifest | `3a0a0871fdeaccb96c780c75a5f943b0575af9e543016abe61580977bd848482` |
| Changed-file list | `ffaad820003615d67f6a7aa63e2c625b8e6f3df28f85284e5ffb7a65b783a12b` |
| Canonical `crates/mgo-core/src/peer_ports.rs` | `dcc9535cd53af293372af17d25a66e3f4c06f9e37d2e1aedf2ef09e6c27666b4` |
| Downstream delta | `3cc765070ca3a283b72f8f8f447ddfbbbe2517cb142b778fe2ff2cfb72e04995` |
| Contract freeze record | `11d7e5cdf8c1609dac893f38b131f527df21cb4ba0fd59da70ef3fcd5e47bcb0` |

The exact manifest contained 174 entries. Every entry was re-read and verified
against its listed SHA-256 with zero mismatches. The WP4 consumed snapshot has
19 exact WP1 entries; all 19 match both the frozen manifest and the files on
disk. The freeze record applies to WP1 source/contracts only and is not treated
as WP4 runtime or device approval.

### Final WP4b handoff and specified sources

| Artifact | SHA-256 |
|---|---|
| `docs/reviews/wp4b-handoff-2026-12-06.md` | `0e771c583b9de954a2b05bccf00deb2d7ad662e553ff6d52b6ce810e24104651` |
| `crates/mgo-peer/src/session/port.rs` | `ce0b8318c33332eac8e426e40f7cf9365176ecc2960462a8b909b802967be22d` |
| `crates/mgo-peer/src/session/mod.rs` | `d43a8c62bf505f0753fc9df1f0e299ad0334f657ba6e3da042fb93bf245e81f3` |
| `crates/mgo-peer/src/host_endpoint/mod.rs` | `c76e241351dabdca3d29ab7ce76d4b5f2a79886d593440cda4a802aec4327b37` |
| `crates/mgo-peer/src/pairing/ownership_contract_check.py` | `241f1ffc427f677f588e239723813a82585f7eb131f7a2e7ce6e6cda58c7ef66` |
| `crates/mgo-peer/src/pairing/security_race_vectors.py` | `cb7e266a94fd2db83d164722fb262527628dbd737dd5f561a69262d8d1c8cae9` |
| `crates/mgo-peer/src/pairing/security_race_vectors.json` | `508201b6ec3685bf186a9a40f00707ef90ba3c9b688d3a947b72067218bc0894` |
| `crates/mgo-peer/src/pairing/mod.rs` | `5fe22a4e8b383c710ef0c38496571da785aa7c1c8c49b9ae3b2c12eb0cdf3e7d` |
| `crates/mgo-peer/src/transport/mod.rs` | `3c1b9a6c89ec3af048e4d66cfb323c75c910fcb23b048a19a3069d1470d9a09a` |
| `crates/mgo-peer/src/mobile_client/mod.rs` | `36c7bd0da4071d9af63a4a4210a14049e44197ea4a7fd1c9c332cbde9bf3eaf5` |

All ten hashes matched. The WP4b handoff itself remains source/contract evidence
only and is not a freeze, Cargo validation, integrated-runtime approval, or
device evidence.

## Changed integration surface

### `crates/mgo-phone-runtime/src/snapshot.rs`

- Replaced stale WP1 live-draft evidence with the frozen WP1 artifact hashes and
  the exact 19-entry WP1 subset consumed by WP4.
- Added final WP4b handoff, port, session, host-endpoint, and ownership-checker
  hashes.
- Preserved the distinction between the complete 174-entry WP1 manifest and the
  smaller WP4 consumed subset.

### `crates/mgo-phone-runtime/src/peer_integration.rs`

- Replaced the stale 11-method adapter with all 21 final frozen methods:
  `pair`, `authenticate`, `negotiate`, `open_session`, `renew_session`,
  `fence_session`, `revoke_pairing`, `close_session`, `map_remote_principal`,
  `authorize_remote_request`, `reconcile_remote_state`, `issue_remote_lease`,
  `renew_remote_lease`, `fence_remote_lease`, `revoke_remote_lease`,
  `transfer_manifest`, `authorize_activation`, `commit_activation`,
  `get_activation_status`, `mark_destination_ready`, and `abort_transfer`.
- Uses exact frozen WP1 request/result DTOs, `RemoteLease`, `StagedTransfer`,
  `TransferRecord`, `ActivationStatusReply`, `PeerAuditContext`, and
  `PeerBridgeError` without converting peer outcomes into the phone-local
  compact status projection.
- Keeps `PeerIntegration` state-free: it retains only references to the port,
  the one `PhoneResidentAuthority`, and the audit hook.
- Keeps authority and policy hooks fail-closed:
  - caller-asserted principal mapping returns `Unauthenticated`;
  - remote authorization returns `AuthorityUnavailable`;
  - reconciliation without evidence returns `OutcomeUnknown`;
  - policy authorization returns `PolicyDenied`.
- Corrected `LocalPeerAudit` to the frozen
  `record(operation, context: &PeerAuditContext, at)` signature.
- Replaced the incomplete test port with an exact 21-method `RecordingPort`.
- Added a valid full `PeerSessionHandle` fixture and a four-way audit-context
  fixture with distinct human/remote/phone/paired-computer slots and
  `human_confirmation: None`.
- Added source tests for pair delegation, fail-closed hooks, and frozen
  operation-specific audit admission. These Rust tests were not executed.

### `crates/mgo-phone-runtime/src/contract_checks.rs`

- Re-exported the frozen WP1 seam hash from `snapshot.rs` instead of duplicating
  a stale hash.
- Added checks for all 21 adapter methods, the frozen audit context, absence of
  fabricated human confirmation in production adapter source, frozen snapshot
  hashes, obsolete-hash prefixes, fail-closed hooks, and second peer-owner
  declarations.
- Retained checks for no WP4 pairing validator, transport, remote session/lease
  state machine, endpoint lifecycle owner, WP4b implementation dependency, or
  public mutable authority accessor.
- Added negative source vectors for method removal, fabricated confirmation,
  stale snapshot evidence, a policy grant, and forbidden second-owner
  declarations. These Rust tests were not executed.

### `crates/mgo-phone-runtime/src/lib.rs`

- Added `snapshot.rs` to the modules inspected by `run_contract_checks()`.

### `crates/mgo-phone-runtime/src/model.rs`

- Documented `OperationStatus` as a compact, non-wire phone-local projection.
- Explicitly prohibited substituting it for frozen `ResultSemantics`,
  `OperationResult`, or `TargetOperationResult`.
- Kept full wire-result construction as an explicit runtime delta rather than
  inventing missing evidence, delivery/effect confirmation, or timestamps.

## Preserved security and ownership invariants

- `PhoneResidentAuthority` remains the sole local authority. Its session,
  claim, lease, queue, approval, retained-result, audit, and fencing behavior
  was not changed.
- Local-human priority, human takeover, single-use expiring approvals,
  authority-clock approval expiry, and automation-cannot-approve behavior were
  not changed.
- WP4 owns no pairing proof validator, transport, remote session store, remote
  lease store, endpoint lifecycle, or mobile client.
- WP4 consumes the shared WP1 port and does not depend on `mgo_peer::` internals.
- No second peer state machine was introduced.
- No human confirmation or transfer authentication was fabricated. Sensitive
  peer operations continue to fail closed until runtime-owned evidence exists.
- Activation observations are forwarded unchanged and remain caller-obligated
  source-ledger transition-clock values; no independent wall clock was added.

## Lightweight validation performed

Commands were run from the WP4 workspace with no network access. The initial
Plane recovery check was non-blocking for this new task and returned
`context_only` with `restore_required: false`; no projection reconstruction was
performed.

| Command/check | Result |
|---|---|
| Read-only WP1/WP4b SHA-256 verification before consumption | PASS: WP1 manifest hash matched; 174/174 entries matched; all specified WP1/WP4b artifact hashes matched. |
| `rustfmt --edition 2024` on the five edited Rust files | Exit 0. Formatted `contract_checks.rs`, `model.rs`, and `peer_integration.rs`; the checker was formatted again after its final guard update. |
| Read-only Python equivalent of `run_contract_checks()` over the actual WP4 modules | PASS: 14/14 source-boundary checks; 21 expected frozen peer methods; 21 exact `RecordingPort` methods. |
| Full obsolete WP1 seam-hash search under WP4 `crates/` | PASS: no obsolete full hash remained. The checker retains only short negative-guard prefixes. |
| `python3 -I /Users/zhanping/orca/workspaces/mgo/penguin/crates/mgo-peer/src/pairing/ownership_contract_check.py` | PASS: WP4b implements all 21 frozen methods; all five frozen artifact hashes matched; exactly one WP4b owner for pairing, transport, session, host endpoint, and mobile client; no second owner in WP3/WP4/packaging paths. |
| `git diff --check` | Exit 0 with no output. Limitation: all WP4 Rust sources are untracked, so this command does not inspect them. |
| `rustfmt --edition 2024 --check` on the five edited Rust files | Exit 0 with no output. |
| Final read-only WP1/WP4b re-verification after source edits | PASS: 174 WP1 entries, zero mismatches; 19/19 WP4 consumed entries matched manifest and disk; all ten specified WP4b artifacts matched. |
| Changed-file manifest SHA-256 verification | PASS: all six listed files matched their post-edit hashes; the manifest self-entry was explicitly omitted. |
| `git status --short && git ls-files` | Confirmed only `README.md` is tracked; `.agent/`, `crates/`, and `docs/` are untracked. No files were staged or committed. |

Cargo build, Cargo test, and Cargo clippy were **not run**, as required. The WP4
worktree has no Cargo manifest. Consequently Rust type/borrow correctness and
execution of all Rust unit tests remain unverified. The static checks above are
source checks only and are not compilation or runtime evidence.

## Remaining Cargo, runtime, and device gaps

1. Wire a runtime-owned human-confirmation signal into sensitive peer
   operations. Until then, operations requiring human confirmation fail closed.
2. Supply a real runtime `TransferAuthenticator`. The final WP4b mock
   authenticator deliberately returns `false`; no transfer authentication is
   fabricated here.
3. Supply source-ledger transition clocks/tokens for activation authorization
   and commit observations. Independent peer wall clocks remain invalid causal
   evidence.
4. Integrate full frozen result construction, including schema, evidence,
   delivery/effect confirmation, and accepted/dispatched/finished/reconciled
   timestamps. `OperationStatus` remains a non-wire local projection.
5. Perform the reserved heavy Cargo/type/borrow/test/clippy validation and
   resolve any issues it exposes. No WP4 Cargo result is claimed.
6. Perform root runtime wiring for `PeerIntegration`; the adapter is currently a
   source-level boundary and is not instantiated by the phone runtime shell.
7. Complete runtime, transport, persistence, native-platform, and real-device
   integration. Mock/source evidence is not device evidence.
8. Item 100 remains incomplete pending coordinator review and the sole heavy
   integration worker.

## Changed-file evidence

The exact post-edit SHA-256 list is in
`docs/reports/wp4-changed-files-sha256.txt`. It covers the five edited Rust
sources and this report. The manifest omits itself because a self-hash would be
self-referential.
