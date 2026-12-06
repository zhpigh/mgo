# WP1 second-remediation fixes: implementation and validation report

Status: item 87 remains **In progress**. This report does not declare freeze or
real-device capability. The coordinator retains independent-review and
architecture-disposition authority.

## Scope and authoritative inputs

Implementation workspace: `/Users/zhanping/orca/workspaces/mgo/wp1-phase1-domain-wire-impl`.

| Input | SHA-256 |
|---|---|
| Second-remediation independent review | `8882922ae0d2c1ca6db23dd831891bb6e3bf2c6905299885ea090dce9b924f0d` |
| Blocked second-remediation candidate manifest | `57b95db576e247821f6398d331a69b41f0ec0603efdd56594dffca359d7bae3f` |
| Blocked candidate changed list | `86d185df50a9175baf5c955b836b72e89576e71ff3d4cc2b5f31b2a269ed9551` |
| Accepted architecture | `c3737d259976c0c79e1aff7fd144d1b1ae00c0e92ae6b4403473344e6fccc2cf` |

The prior candidate manifest and changed-list snapshots are preserved under
`reports/raw/`. The new exact manifest and changed-file list are generated and
verified by `docs/reviews/regenerate_remediation_provenance.py`; their final
hashes are published in the coordinator completion message to avoid a circular
hash dependency.

## Finding-by-finding disposition

### Blocking findings

- **B1 — target-general result semantics: fixed.** `TargetOperationResult` now
  carries the complete result semantics, including observation evidence,
  independent `lease_invalidated`, error, and optional dispatch/finish/reconcile
  timestamps. Both device-scoped and target-general results share
  `ResultSemantics`; target validation retains authority-scope checks without
  requiring a phone `DeviceId`. Confirmed, NotObserved, and Contradicted effects
  require observation evidence; Confirmed iff DeliveredVerified. Timestamp
  correlation and unknown-outcome/no-fabricated-time constraints are enforced.
  Wire response and event validation use the same validator. Core, wire, and
  deterministic vectors cover missing evidence/fields, contradictory delivery
  and effects, and invalid timestamps.
- **B2 — activation causal order: fixed at the contract boundary.** Durable
  activation authorization records `issued_at`; core record/commit and peer
  commit validation reject `activated_at < issued_at`. The contract explicitly
  assigns authorization and receipt timestamps to the source-ledger transition
  clock domain; unsynchronized peer wall clocks are not causal evidence. Tests
  cover backdated receipts in core, peer, and durable-record validation, plus
  exact lost-ack receipt retry with unchanged durable record/update time and no
  source-dispatch effect in this pure contract API. This is not runtime
  dispatcher integration evidence.

### Follow-up observations

- **DeliveryUncertain with WasDispatched::True: resolved as valid.** This records
  proven adapter dispatch independently from uncertain target-backend delivery;
  `unknown` is not used to erase known dispatch. Exhaustive core and vector
  matrices cover it.
- **Remote lease renewal predating issuance: fixed.** Renewal observations use
  the target-session clock domain and cannot predate `lease.issued_at`; a
  negative core/peer test covers this.
- **ActivationStatusReply combinations: tightened.** Status/recovery-action and
  receipt presence are checked against a closed table, with positive and
  negative tests.
- **`emergency_only`: resolved structurally.** Emergency fencing requires both
  session policy authorization and the `emergency_fence` capability. Normal
  fencing remains a separate path subject to runtime/session binding and a
  strictly advancing fence epoch. Tests cover authorization omissions and the
  non-emergency path.

Accepted §5.13 semantics remain preserved: source `requested` finishes admitted
work but permits no new mutation and remains sole ledger owner through
`commit_authorized`; destination `active` is retained-key-status-only until
`ready`; missing/unverifiable aliases are `transfer_incomplete`; one lineage may
span target IDs; lost activation acknowledgement resolves from the durable
receipt without a second commit or source dispatch.

## Canonical peer seam and vectors

Canonical path: `crates/mgo-core/src/peer_ports.rs`.
SHA-256: `dcc9535cd53af293372af17d25a66e3f4c06f9e37d2e1aedf2ef09e6c27666b4`.

The generated Phase 1 vector manifest is
`crates/mgo-protocol/test-vectors/phase1/manifest.json`; it includes the new
`target-result-semantics.json` (18 cases). The vector checker reports **18 Phase
1 vectors passed**. Deterministic regeneration produced identical manifest
SHA-256 `231889e8b6c4d02b7bbd8d00bd416d087f300ddb2da523efd297d3b2eaa06c2c`
before and after generation.

## Validation evidence

Raw logs and command/exit-status metadata are retained under
`reports/raw/wp1-second-remediation-fixes-*-20261206.*`; aggregate metadata is
`reports/raw/wp1-second-remediation-fixes-validation-20261206.json`.

| Gate | Result |
|---|---|
| `cargo fmt --all -- --check` | Passed (exit 0) |
| `cargo test --workspace` | Passed: 116 tests, 0 failed (exit 0) |
| `cargo clippy --workspace --all-targets -- -D warnings` | Passed (exit 0) |
| Phase 1 vector checker | Passed: 18 vectors (exit 0) |
| Deterministic generator with before/after manifest comparison | Passed; identical SHA-256 above (exit 0) |
| WP2 checker | Failed, exit 1, on its own `typed.discover_targets.request_limit.100` row: checker accepts only `{0, 1, 1024, 1025}`. No WP2 files were edited. |

The WP2 failure is recorded precisely in its retained log. It remains a
cross-workspace checker/vector inconsistency and is not represented as a WP1
pass.

## Remaining risks and non-claims

- Item 87 remains in progress pending coordinator disposition and any further
  independent review.
- The WP2 checker/vector inconsistency remains outside this task's allowed scope.
- Lost-ack idempotency is proven at the pure core/peer contract boundary only;
  this does not prove runtime source-dispatch integration.
- Mock contracts/vectors do not establish device, transport, persistent-store,
  platform-adapter, UI, or integrated-runtime capability.
- No forbidden workspace was edited. No device, credential, network,
  external-service, commit, push, merge, release, PR, cleanup, or deletion action
  was performed. No freeze or device capability is claimed.
