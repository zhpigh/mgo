# ADR 0002: Phase 1 domain and wire contract

- Status: proposed for WP1 integration
- Scope: shared contract, deterministic mock conformance, and integrated Phase 0 working-tree validation
- Normative architecture source: `/Users/zhanping/orca/workspaces/mgo/phase1-system-architecture/docs/architecture/phase1-system-architecture.md`
- Normative architecture SHA-256: `c3737d259976c0c79e1aff7fd144d1b1ae00c0e92ae6b4403473344e6fccc2cf`
- Historical phone-only architecture SHA-256 retained as provenance: `57de65cbfd8f09b05b31116b9f74664c03f2c7ed7cf1d25aef42043c2ab7e0c0`
- Work-package/DAG source: `/Users/zhanping/orca/workspaces/mgo/phase1-system-architecture/docs/architecture/phase1-work-packages-and-dag.md`
- Work-package/DAG SHA-256: `a5f2d349dbb0a9b5e59b1044ed5c2b0584162f1a35c2cddaea32ebe44bcf8fe5`

This ADR records the shared Phase 1 contract added by WP1. It does not claim
device, daemon, broker, durable-storage, peer-transport, UI, or platform capability.
Vectors and mock authorities prove contract behavior only.

## Context

Phase 1 needs one stable vocabulary across domain crates, protocol schemas, the
future daemon, adapters, clients, and peer runtimes. The contract must make unsafe
ambiguity impossible to represent quietly: stale ownership, uncertain outcomes,
replayed human credentials, idempotency reuse, incomplete authority transfer,
frame loss, stale UI references, and incompatible protocol versions fail closed.

The revised architecture above generalizes the original phone-only scope to both
deployment modes and all control directions. WP1 does not modify the active
architecture workspace. Earlier reports and manifests that name the historical
hash remain historical records rather than evidence against the revised baseline.

## Decision

### Additive module boundary

Phase 1 is added under:

- `crates/mgo-core/src/phase1/`
- `crates/mgo-core/src/peer_ports.rs`
- `crates/mgo-protocol/src/phase1/`

Both crate roots expose `pub mod phase1;`. `peer_ports` is a model-neutral seam
and implements no transport or session state machine. The implementation uses
the Phase 0 workspace's existing `serde`, `serde_json`, and `thiserror`
dependencies. Root manifests and lockfile belong to the integration baseline,
not to this contract decision.

### Model-neutral target and authority identity

`DeploymentMode` has `desktop_installation` and `mobile_embedded` values.
`ControlDirection` has `local_desktop`, `connected_phone`, `local_phone`, and
`connected_computer` values. Direction determines deployment mode and target
kind:

| Direction | Deployment mode | Target kind |
|---|---|---|
| `local_desktop` | `desktop_installation` | `desktop_app` |
| `connected_phone` | `desktop_installation` | `connected_phone` |
| `local_phone` | `mobile_embedded` | `phone_app_surface` |
| `connected_computer` | `mobile_embedded` | `desktop_app` |

`TargetId` identifies the logical target. `TargetLineageId` is stable across
authority transfer, even when source and destination `TargetId` values differ.
`DeviceId` retains its stable meaning for connected phones; it is required for
`connected_phone` and forbidden for desktop-app and phone-app-surface targets.
Desktop targets require `AppId`; phone-app-surface targets require both `AppId`
and `SurfaceId`.

`AuthorityScope` records the target lineage/target/kind, deployment and control
direction, optional connected-phone/app/surface identity, and optional
`origin_peer_id` + `pairing_id` + `authenticated_remote_principal` context. The
remote identity fields are all present or all absent. A remote session
generation may be absent before a session exists, but cannot exist without
remote identity. A remote session generation changes on reconnect.

`PeerId`, `PairingId`, and `RemotePrincipalId` are distinct opaque types.
Caller-supplied actor data is never authoritative. `PeerAuthorityHook` requires
a runtime-attested `map_remote_principal` result before a remote principal can
be represented as authenticated.

For direction D (`connected_computer`), the target is the paired computer's
`desktop_app`, not the phone's `phone_app_surface`. A typed subordinate
`RemoteLease` is required for every direction-D authorization and is bound to
the pairing, authenticated remote principal, target session, claim, fence,
nonempty allowed actions, expiry, and exact capability/policy snapshots. Lease
issue, renewal, fencing, revocation, expiry, and reconnect all remain subordinate
to the target session; reconnect advances the remote session generation and
cannot silently reuse a stale lease. Renewal evidence uses the same target-session
clock domain as the lease and cannot predate `lease.issued_at` or reach/pass the
existing expiry; a requested TTL must produce a strictly later expiry.

`TargetSession` also records the runtime boot ID, daemon instance ID, backend
instance ID, and negotiated protocol/schema versions. Session validation rejects
zero generations and non-current versions; live observations, human grants,
fences, cancellations, and actions must match the exact session runtime/backend
identity. Restart, reconnect, backend replacement, and version changes therefore
cannot silently inherit another instance's authority.

Peer audit attribution keeps four identities separate: the human actor and
confirmation, the authenticated remote principal, the phone app, and the paired
computer. `AuditRecord` requires `PhoneAppRuntimeEvidence` that binds the phone app,
phone device/session, pairing, paired computer, and observation time; a direction-D
target's desktop `app_id` is never inferred to be the phone `app_id`. `AbortTransfer`
is included in this four-way attribution requirement.

### Generations and original durable scope

Claim, session, lease, fence, transport, discovery, UI, transform, event, and
capability generations remain distinct typed monotonic values. They cannot be
accidentally substituted for one another. A session is valid only while its
exact device, claim ID, and claim epoch match a currently granted,
backend-exclusive claim. Lease validity additionally requires the exact
`(device_id, session_id, lease_id, actor_id, fence_epoch)` tuple.

Claim defaults are 5,000 ms heartbeat, 15,000 ms expiry, and a 2,000 ms dispatch
safety margin. Reaching the safety margin is not safe dispatch capacity.

`OriginalOperationScope` is the immutable authenticated tuple captured at first
admission:

```text
(authority scope, actor ID, claim scope, session ID, session generation,
 claim epoch, fence epoch)
```

It is retained with the operation through crash recovery and successor authority
reconciliation. `ClaimScope` and `DeviceId` are required only for connected-phone
targets and are forbidden for desktop-app and phone-app-surface targets. Missing,
partial, or inconsistent original scope fails closed; recovery never fabricates a
new session, claim, or fence tuple. `TargetActionEnvelope` carries this immutable
original scope together with its idempotency key, canonical request hash, and
original payload hash, so target-general actions use the same durable continuity
contract without inventing phone identity.

### Durable idempotency ownership

The authority selected by target scope is the sole owner of the durable ledger
and retention policy. `mgo-core` accesses it only through the authority boundary,
not through an in-memory fallback or a core-owned authoritative store.

The durable lookup identity is:

```text
(authority scope with remote_session_generation normalized to absent,
 target_id, actor_id, idempotency_key)
```

Pairing and authenticated remote-principal context remain part of identity.
Remote session generation is normalized out only for lookup so reconnect resolves
the same retained operation; the complete original generation remains immutable
in `OriginalOperationScope`. Identity is independent of session, claim, daemon or
runtime boot, transport, reconnect, lease, and local claim/fence generations.

Canonical request identity uses:

```text
canonicalization: mgo-action-canonical-json-v1
schema:           mgo.action.v1
hash:             SHA-256, encoded as 64 lowercase hexadecimal characters
```

Canonical bytes are compact JSON with recursively sorted object keys and stable
array order. The canonical value includes schema, canonicalization ID, target
and authority identity, actor, typed action, relative timeout, idempotency key,
and typed preconditions, wait predicates, postconditions, deadlines, delivery and
held-input cleanup semantics. It excludes operation ID, mutable session/claim/
fence/daemon/runtime/transport generations, request/correlation IDs, and absolute
deadline. Reusing a key with a different canonical hash is
`idempotency_conflict`; reuse with the same hash returns retained identity/result
without redispatch.

### Receipt, result, and authority-observed consistency

Dispatch acceptance and the recorded result are validated atomically. An
`accepted` receipt requires `was_dispatched=true`, and its `dispatched_at` must
equal the receipt's authority-observed `observed_at`. A not-accepted receipt
cannot represent proven dispatch. Status or timestamp mismatches fail before the
candidate mutation commits; rejected updates leave the retained record unchanged.

`CurrentValidity.reconciled_at` and unknown-result `OperationResult.reconciled_at`
or `TargetOperationResult.reconciled_at` are explicit authority-observed times
supplied to lookup/reconciliation. They are never copied from acceptance, receipt,
or client time. A retained terminal result can remain true while every
lease/session/fence from its original dispatch is stale.

### Closed operation result and compatibility deltas

`OperationState`, `OperationOutcome`, and `WasDispatched` remain closed. Unknown
is first-class, not conversion to success or failure. `WasDispatched` is tri-state
and serializes unknown as JSON `null`.

The historical exhaustive table is preserved:

| State | Outcome | Was dispatched | Finished |
|---|---|---|---|
| `accepted` | `pending` | `false` | no |
| `queued` | `pending` | `false` | no |
| `dispatched` | `pending` | `true` | no |
| `completed` | `completed` | `true` | yes |
| `failed` | `failed_no_effect` | `false` or `true` | yes |
| `failed` | `partial_effect` | `true` | yes |
| `failed` | `unknown` | evidence-backed tri-state | yes |
| `cancel_requested` | `pending` | `false` or `true` | no |
| `cancelled_before_dispatch` | `not_dispatched` | `false` | yes |
| `cancelled_by_backend` | `failed_no_effect`, `partial_effect`, `completed`, or `unknown` | `true` | yes |
| `timed_out_before_dispatch` | `not_dispatched` | `false` | yes |
| `fenced` | `not_dispatched` | `false` | yes |
| `outcome_unknown` | `unknown` | evidence-backed tri-state | yes |

There are 198 historical combinations: 20 valid and 178 invalid. Dispatched work
cannot later become `not_dispatched`. After restart or lost evidence, the result
becomes `state=outcome_unknown`, `outcome=unknown`, preserving dispatch uncertainty.

`EffectConfirmation` and `DeliveryDisposition` are explicit orthogonal deltas,
not aliases for the historical outcome. Effect values are `not_requested`,
`pending`, `confirmed`, `not_observed`, `contradicted`, `unknown`, and
`unsupported`. Delivery values are `not_delivered`, `delivery_uncertain`,
`delivered_unverified`, `delivered_verified`, and `unknown`.

The exhaustive 70-row compatibility matrix covers seven effect values, five
delivery values, and evidence present/absent. Its exact anchor is
`state=completed`, `outcome=completed`, `was_dispatched=true`, where the valid
delivery values are `delivery_uncertain`, `delivered_unverified`,
`delivered_verified`, and `unknown`. Adapter dispatch and target-backend delivery
are independent facts: `DeliveryUncertain` with `WasDispatched::True` means the
adapter dispatch is proven while backend delivery remains uncertain. `unknown`
is not a substitute for discarding a proven dispatch fact. `confirmed` is valid
exactly with `delivered_verified`; `confirmed`, `not_observed`, and `contradicted`
require observation evidence. Backend completion alone never proves the requested
postcondition.

Device-scoped `OperationResult` and target-general `TargetOperationResult` use the
same identity-free `ResultSemantics` validator. The target result adds authority
scope and session/claim/fence/actor binding but requires no phone `DeviceId`; it
carries the complete outcome, tri-state dispatch, effect, delivery, independent
`lease_invalidated`, error, evidence, and accepted/dispatched/finished/reconciled
timestamp fields. Target responses and target events invoke that same validator.
Terminal state requires an actual finish time, unknown outcome requires an actual
reconciliation time, true dispatch requires an actual dispatch time, and all
supplied times must preserve acceptance → dispatch → finish → reconciliation
order. Missing or contradictory fields fail closed rather than being normalized.

Cancellation is not rollback. A client timeout ends waiting only and does not
prove no effect. Backend-confirmed outcomes require typed evidence; unsupported or
pre-dispatch-only capabilities cannot claim backend-confirmed results.

### Normative retry decisions

The retry table covers every delivery disposition with same-key/same-payload,
same-key/different-payload, and new-key behavior before, during, and after
transfer, and with destination state `import_incomplete`, `active`, or `ready`.

- During transfer no new mutation is admitted; mutation-disabled recovery takes
  precedence over payload-conflict classification.
- After transfer, a missing or unverifiable retained-key alias is
  `transfer_incomplete` and takes precedence over same-key/different-payload
  conflict classification. It is never treated as a new key.
- With a verified imported alias, same-key/same-payload returns the retained result
  or preserves unknown resolution without redispatch; same-key/different-payload
  is `idempotency_conflict` without redispatch.
- New-key admission is allowed only for proven `not_delivered` while authority is
  ready. Uncertain, unverified, verified, or unknown delivery requires observation
  or reconciliation.
- After transfer, `active` may answer retained-key status only; new mutation waits
  for `ready`.

The 135-row matrix defines `normative_ready_state` precisely as
`transfer_stage=after_transfer AND destination_state=ready`. It contains 15 such
normative rows and 120 incomplete/active recovery rows. Every row records
authority owner, disposition, redispatch permission, and optional closed error
code. This precedence wording is proposed for coordinator disposition on item
87; no architecture workspace file was edited.

### Authority transfer and durable recovery

Transfer uses `TargetLineageId`, `TransferId`, `OperationLineageId`, and
`IdempotencyAliasId`. The immutable original durable tuple is transferred, and an
explicitly authorized destination-scoped alias maps destination lookup to the same
operation lineage. The original target-scoped canonical request hash and immutable
original payload hash remain unchanged; destination canonical identity may differ
when target/session scope differs. Transfer endpoints may therefore have different
target IDs and epochs within one stable lineage.

A typed transfer carries pairing and one-time directional transfer-grant context.
Only host-mediated (`connected_phone`) ↔ phone-resident (`local_phone`) endpoint
orientations are valid; `local_desktop` is not a transfer endpoint. Pairing and
grant checks are part of authentication, import, and staging rather than an unused
helper. The exported destination-alias resolver itself requires destination
authorization, pairing/principal/grant context, the allowed endpoint orientation,
and a valid destination target kind; there is no unauthorized resolver overload.
Every transferred record carries the complete authenticated
`manifest.source.authority_scope`, and every peer transfer session must equal the
source or destination endpoint scope appropriate to the operation. Canonical
per-record hashes cover every field except `record_hash`; manifest hashes cover
every field except `manifest_hash` and nested `record_hash`. Import verifies exact
record count, per-record and manifest hashes, duplicate/conflicting original
durable tuples, duplicate/conflicting aliases, and completeness. Duplicate identity
uses the same normalized `IdempotencyKeyScope` as durable lookup, including remote
session-generation normalization. Empty manifests and incomplete imports fail
closed.

Phases are `requested`, `source_sealed`, `reconciled`, `exported`, `staged`,
`commit_authorized`, `active`, `ready`, `completed`, and `aborted`.

- The source remains sole ledger owner through `commit_authorized`. `requested`
  may finish already admitted work but admits no new mutation.
- `SourceSealReceipt` proves the old session/claim/fence epoch sealed, queued work
  rejected, and cancellation and held-input cleanup requested. Public
  `seal_transfer_source` and `reconcile_transfer_manifest` attach that seal and
  freeze the hash-covered manifest atomically; `apply_transfer_transition` handles
  the remaining phases. Every transition rejects time earlier than the durable
  `updated_at`, including exact-evidence retries.
- Activation requires a frozen manifest at `reconciled` and typed one-time
  authorization/status. `DestinationGenerationEvidence` is destination-runtime
  observation for the destination epoch and binds its session/claim/fence and
  daemon/backend identity independently of source generations. Authorization,
  durable receipt, and readiness each reject zero or unproven destination
  generations, mismatched destination sessions, and replaced backends. Public
  APIs are `authorize_activation`, `commit_activation`,
  `mark_destination_ready`, `abort_transfer`, and fallible
  `resolve_activation_commit`; peer/wire operations expose authorization, commit,
  status, readiness, and abort. `ActivationStatus` has no unused `Authorized`
  variant; authorization is represented by the attached authorization evidence.
  The durable authorization records `issued_at` as the causal prior-transition
  token in the source ledger's transition clock domain. Destination receipts use
  that same domain; unsynchronized peer wall clocks are not comparable evidence.
  Core and peer validation reject `activated_at < authorization.issued_at`, and
  `ActivationStatusReply` permits only its closed status/recovery/receipt table.
- `TransferredOperationRecord::required_input_cleanup` is hash-covered. The union
  of every frozen-manifest record's required cleanup must equal the source seal's
  expected cleanup before readiness can succeed.
- Atomic `active` makes the destination sole owner. A lost activation
  acknowledgment or otherwise uncertain outcome resolves as
  `ResolveActivationCommit` through the durable activation receipt. Receipt hash,
  destination session/claim/fence freshness, and complete cleanup coverage are
  verified; recovery is side-effect-free and never causes a second commit or
  source dispatch.
- Same-phase activation retries are idempotent. A proven pre-activation abort
  requires the source seal/proof and a fresh source epoch before source-only work
  may resume.
- `DestinationReadinessReceipt` proves fresh session/claim/fence generations,
  backend identity/exclusivity, permissions, audit availability, and confirmed
  held-input cleanup before `ready`. Every reported cleanup must be `Confirmed`
  with evidence.
- Retained same-key results and unknown outcomes survive transfer. They never
  trigger same-key redispatch. No mutation resumes until readiness checks pass.

`PeerBridgePort` defines typed target/authority-scoped request/reply/error
boundaries for a future bridge. It includes remote-lease issue/renew/fence/revoke
and transfer operations. It deliberately contains no peer transport, pairing state
machine, credential store, or authority implementation.

### Harness-neutral interfaces and typed discovery/audit

MCP, CLI, Skill, custom scripts, and SDK/API use the same authenticated actor,
authority, native policy, privacy, audit, idempotency, and unknown-outcome rules.
No interface can bypass authority or native policy.

Negotiation intersects caller-requested operations with runtime-policy-allowed
operations deterministically. Capability disclosure is filtered by authenticated
actor and native policy, but filtering never grants authority. The closed error
taxonomy is identical across interfaces.

Discovery and audit summary are typed request/response operations, not runtime
events: `DiscoverTargets`/`Targets` and `GetAuditSummary`/`AuditSummary`. Both
requests validate the authenticated `ActorIdentity`. Requests and responses enforce
nonzero, bounded limits; discovery rejects duplicate targets and invalid authority
scopes; audit summaries validate every embedded record. Session and lease response
variants apply full domain validation, and action-accepted,
human-grant-released, subscription-closed, and session-changed responses/events
apply their complete semantic validators.
Capability disclosure still cannot elevate caller authority. Harness operations
use protocol-aligned vocabulary and outcomes, including pairing-aware operations,
activation/status/readiness/abort, and audit summaries. Targetful Harness requests
must match the embedded peer request's target/authority scope exactly; targetless
pair/authenticate/negotiate/revoke operations remain scope-free. Operation-specific
actor and human-confirmation rules still apply after scope matching.

### Public bounds and duplicate-field parsing

Public domain, peer, transfer, Harness, and wire boundaries enforce a 1,048,576-byte
overall request/response/event limit, 16,384-byte text and evidence interpretation
limits, 65,536-byte proof limits, 1,024-item generic collection limits, 4,096
transfer-record and observation-node limits, and 256 capability-record limits.
`decode_event_envelope` enforces the serialized event-byte bound before JSON
allocation and then applies the negotiated-version and semantic validators.
Exact-boundary Rust tests and deterministic vectors cover accepted and rejected
edges.

All reviewed Serde boundaries are closed with `deny_unknown_fields`. Parser tests
and vectors additionally prove rejection of duplicate known fields at the envelope,
payload, request, actor, action, and transferred-record boundaries; permissive JSON
parsing is not accepted as conformance evidence.

### Held inputs, waits, and action constraints

Held-input cleanup is separate from cancellation and is never reported as
rollback. Cleanup outcomes and evidence are typed; destination readiness fails
closed unless every reported held-input cleanup is confirmed.

Preconditions and postconditions are typed. Waits are bounded observation loops
with explicit deadlines and condition predicates, not fixed sleeps presented as
evidence. Timeout ends waiting without proving effect absence. Retry and cleanup
dispositions remain explicit.

### Human trust and authority

Only `human_broker_verified` is human authority. Same-user AI, scripts, MCP, and
UI-like callers are `ai_or_untrusted_same_user`; display names, remote caller
assertions, and interface identity cannot elevate them.

A human takeover credential is one-time, short-lived, and bound to exact actor,
target/device, session, claim, claim epoch, OS user, and OS login-session scope.
The broker verifier contract is atomic `verify_and_consume`; a separate check and
later consume is non-conformant. Credential IDs may be audited, but proof material
must not be.

Human input authority is a separate revocable `HumanActionGrant`, issued only
after the fence transition and backend-exclusivity check. The grant is scoped to
allowed action kinds, exact session/claim/fence, OS identity, and expiry. On the
wire, human mutations use `SubmitHumanAction { grant_id, action }`; generic
`SubmitAction` accepts only the AI/untrusted actor class, and live admission must
validate the explicit grant.

Emergency fencing is fence-only. `EmergencyFenceDecision` has no credential or
grant field and `grants_human_authority()` is always false. It may remove queued
AI work and request backend cancellation, but never creates human authority.
For target sessions, `TargetFenceRequest.emergency_only=true` structurally requires
both session-policy authorization for `EmergencyFence` and the `emergency_fence`
capability at the session/runtime boundary. The normal fence path
(`emergency_only=false`) uses the same session binding and strictly advancing
fence epoch without claiming emergency authorization; emergency fencing remains a
distinct authorization path rather than an alias for every fence.

### Dispatch, audit, capabilities, and errors

Admission validates exact negotiated version, schema family, action shape,
authority/claim/session/fence context, and deadline before queueing or dispatch.
Audit is append-only and redacted at the boundary. Normal mutation requires the
main audit sink. Emergency fencing or takeover may use the reserved crash-durable
fence journal; if unavailable, full, or corrupt, the operation is denied or
degraded rather than acknowledged without durable evidence.

Capability records are per target and operation. They carry L0-L4 evidence,
evidence references and hashes, schema/version ranges, constraints, permissions,
cancellation semantics, confidence, and runtime availability. Runtime demotion
does not erase historical evidence. Absence of evidence is L0, not inferred
support.

`ErrorCode` is a closed wire taxonomy. Messages are static and redacted. Raw
platform diagnostics, account identifiers, serials, and secret provider output
are not protocol errors. Envelope-version mismatch is
`protocol_version_mismatch`; same-envelope negotiation with no compatible version
is `protocol_version_incompatible`. An event envelope must exactly correlate its
event ID, sequence, and timestamp with the embedded audit record.

### Frame streams and UI-tree references

A frame stream is scoped by target/session/stream/subscription. Delivery is
bounded by explicit credits and a credit generation; each token carries the
authorizing generation, so later grants cannot revive stale tokens. The contract
supports newest-frame preference or credit-based delivery. Drops are explicit and
counted by exact inclusive sequence range and reason; ranges are ordered and
non-overlapping. Preview backpressure must not stall control, heartbeat, audit,
or fencing traffic.

A UI-node reference is scoped by target/session/tree/revision/node and has an
expiry. Semantic actions require expected revision. Navigation, input, rotation,
app switch, session change, or backend/UI generation change invalidates references
and cached snapshots. Stale or out-of-scope references fail with `stale_reference`
or `tree_invalidated`; they are never resolved against a newer tree silently.

UI snapshots contain redacted node summaries, not raw node text. Parent references
must resolve inside the snapshot and may not point to themselves. Cache policy is
bounded, has positive TTL/snapshot limits, and cannot persist node text.
Invalidation replacement revisions advance beyond the invalidated revision.

### Privacy and protocol compatibility

The audit boundary cannot represent raw input text, keys, clipboard content,
frame bytes, UI-node text, serials, account IDs, or broker proof material.
Coordinates are omitted by default. Redaction happens before durable logging.
Sensitive action values may cross only the authenticated adapter boundary and
have redacted `Debug` output. `SecretProof` uses that redacted boundary instead of
raw `Vec<u8>` proof fields.

Protocol and schema versions are explicit. Negotiation requires the same major
version and inclusive overlap between minor-version windows, selecting the highest
common minor. Current protocol and compatibility window are `1.0`. Every request,
response, and event envelope must match the negotiated version exactly; there is no
silent fallback. Closed taxonomy or safety-semantics changes are major changes.

## Consequences

- Unsafe states are explicit and testable without platform adapters.
- The durable idempotency and transfer boundaries cannot be bypassed by core or
  interface adapters.
- Privacy is structural in audit, event, and secret-proof types.
- Future daemon, peer, broker, and adapter work must preserve these exact
  fail-closed contracts.
- Contract changes require deliberate versioning, deterministic vector
  regeneration, and a new exact file-set/hash manifest.

## Unresolved implementation choices

These remain outside WP1:

1. Production SHA-256 implementation and dependency selection.
2. Durable ledger schema, filesystem layout, encryption, signing mechanism, and
   retention above the 24-hour minimum.
3. Human Control Broker proof format, key distribution, and local transport.
4. Daemon IPC framing, authentication transport, and reconnect procedure.
5. Adapter-specific cancellation evidence and backend receipt formats.
6. UI-tree cache size/eviction limits beyond bounded credits and invalidation.
7. Whether operation IDs receive a stricter UUID version/variant policy; WP1
   validates canonical UUID-shaped syntax only.
8. The exact process for reserving and fsyncing fence-journal capacity before
   acknowledging an emergency transition.

## Integrator checklist

1. Apply this contract atop the authorized Phase 0 working-tree integration
   baseline; preserve actual source path and hash provenance.
2. Keep CI, platform adapters, UI, peer internals, and unrelated worktrees under
   their owning work packages.
3. Run `cargo fmt --all -- --check`, `cargo test --workspace`, and
   `cargo clippy --workspace --all-targets -- -D warnings` in the integrated
   workspace, retaining raw output.
4. Run the standard-library vector checker documented in
   `crates/mgo-protocol/test-vectors/phase1/README.md`; regenerate changed vectors
   deterministically and record new hashes.
5. Publish one final exact WP1 file-set/SHA-256 manifest before declaring the
   shared contract frozen.
6. Implement production authority, broker, daemon, peer, and adapter behavior in
   later work packages without weakening these contracts.
