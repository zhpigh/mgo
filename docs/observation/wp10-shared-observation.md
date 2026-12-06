# WP10 shared observation

## Status and boundaries

WP10 adds the mock-first `mgo-observation` crate on branch
`zhpigh/feat-wp10-shared-observation`, based on `1b10bbe5661cf3290ed180b661acf9483dd52b1a`.
Item 97 is Done. Item 101 remains open pending coordinator review of both the WP5 and WP10
reports.

The crate implements bounded observation policy and deterministic state machines. It does not
implement native capture, accessibility APIs, OCR, codecs, hardware adapters, target or peer
authority, UI, or transport. Shared `mgo-core`/`mgo-protocol` files and runtime workspaces were not
edited. Frame/tree observation remains independent from action access.

Evidence level for all vectors is **L0/L1 mock-only**. No device, credential, network, external
service, commit, push, merge, release or PR was used.

## WP1 consumed snapshot

WP10 now consumes the frozen WP1 candidate identified by the coordinator:

- Workspace: `/Users/zhanping/orca/workspaces/mgo/wp1-phase1-domain-wire-impl`.
- Exact manifest: `docs/reviews/wp1-final-file-set-sha256.txt`.
- Manifest SHA-256: `3a0a0871fdeaccb96c780c75a5f943b0575af9e543016abe61580977bd848482`.
- Manifest verification: all 174 listed files matched; SHA-256 and exit evidence is retained in
  `docs/reports/wp10-frozen-wp1-refresh-2026-12-06.md`.
- Freeze record:
  `/Users/zhanping/orca/workspaces/mgo/wp1-final-independent-review/docs/reviews/wp1-contract-freeze-2026-12-06.md`.

Consumed frozen WP1 source hashes (paths are relative to the WP1 workspace):

```text
5e555766cf6b7440eb0992605ac6f8f8ad0bf536af82407958e39cba63c7dfc9  crates/mgo-core/src/phase1/audit.rs
dd2799a588437896ddd42d85bf81a6ef58a305675f47881ac1feb42a1688ddea  crates/mgo-core/src/phase1/capability.rs
f83b7152c64ccfbf1f663aa0158e236a7ec5e44449472d789e300b781882bb3d  crates/mgo-core/src/phase1/delivery.rs
38ad3485b95caa119063eb7b2e958a98a9fcbce8ccb13d7abcb56038e919e2ac  crates/mgo-core/src/phase1/error.rs
7a60d3bdfacdb0a38a799953058e3ff6830e69df4ecfce4a9c4055b39e676f4c  crates/mgo-core/src/phase1/identity.rs
392865e38eee8a4a6c0cf9edad2283348effa1cf1c7c421c63ab07a193c1cec8  crates/mgo-core/src/phase1/observation.rs
613e21e85a2d09405e92ae96229fb150672f5643909857ed83563b649a6147b6  crates/mgo-core/src/phase1/result.rs
7ca70d4177675d653b501786dc3fc08ef183fcf9e4631d220bf55dde13ac7000  crates/mgo-core/src/phase1/target.rs
049a37901bc78d1b49bc57108fa39d95ecd3e92d1635b62285cebc6b20ee2343  crates/mgo-protocol/test-vectors/phase1/frame-credit-drop.json
7e01aad1fd257acf84c7e08a4f473ff06f4f7111d9bde061ff007cbcaefc7327  crates/mgo-protocol/test-vectors/phase1/ui-tree-invalidation.json
c9626fdb1941de1c9524b0676560572c0f3d2f172953532d462372bdbdfb0c55  crates/mgo-protocol/test-vectors/phase1/result-taxonomy.json
```

The earlier provisional snapshot hashes in WP10 history are superseded by the frozen values above.
The architecture contract read alongside the snapshot was
`/Users/zhanping/orca/workspaces/mgo/phase1-system-architecture/docs/architecture/phase1-system-architecture.md`,
especially observation, adapter-boundary and §5.7–5.10 guidance. This document was context, not a
runtime dependency or an implementation input file copied into this worktree.

## Components

| Module | Responsibility |
| --- | --- |
| `frame` | Subscription metadata, credits, bounded queues, newest preview, exact drop ranges/counters, discontinuity and teardown. Stores no pixel/codec bytes. |
| `tree` | Exact device/session scope, revision-scoped references, expiry, revision floors, invalidation, stable adapter-issued element IDs and provenance. |
| `artifact` | Separate screenshot/OCR grants, redacted metadata, temporal consistency, freshness, scope revocation and bounded records. Stores no OCR text or image bytes. |
| `state` | Typed fresh state observations with generation ordering and a bounded latest-state buffer. |
| `wait` | Single-poll condition predicates and WP1's shared effect-confirmation dimension; no fixed sleeps or implicit capture. |
| `control` | Reserved bounded control/heartbeat/audit/fence lanes independent of media backpressure; heartbeat coalescing and explicit overflow. |
| `ports` | Opaque codec, GPU/surface and ownership seams with no OS/windowing/graphics details. |
| `remote` | Explicit grant and policy revision, expiry, exact scope, class checks, revocation and default deny. Sensitive artifacts require a second artifact grant. |

Geometry is supporting evidence only. `StableElementId` is validated and adapter-issued; it is not
derived from coordinates, role, text or array position. Reuse within a UI generation checks role and
provenance source for identity continuity. A new UI generation does not inherit identity continuity.

## Frozen contract alignment

`mgo_observation::EffectConfirmation` is a re-export of
`mgo_core::phase1::delivery::EffectConfirmation`, including its seven frozen variants and
`requires_observation_evidence` behavior. `confirm_effect` maps an unsupported predicate to
`EffectConfirmation::Unsupported`; unknown/inconclusive evaluations remain `Unknown`. Confirmed,
contradicted and not-observed postconditions continue to require the corresponding fresh scoped
observation evidence and never rewrite the operation's lifecycle/outcome fields.

The Rust test fixture constructs the full frozen `OperationResult`, including
`effect_confirmation` and `delivery_disposition`. Device-scoped and target-general WP1 results share
`ResultSemantics`; WP10 delegates result validation to that implementation and does not create a
weaker local result model. In particular, `DeliveryUncertain + WasDispatched::True` remains valid,
and `Confirmed`/`NotObserved`/`Contradicted` require observation evidence while `Confirmed` is
valid only with `DeliveredVerified`. The source-ledger transition-clock caller obligation is
retained; WP10 does not infer causal time from independent peer wall clocks.

The frozen `observation.rs` is unchanged relative to the earlier blocked-remediation candidate
(prior hash `fb9e31cc27e8f9ce029bd508fdcbec4874c3831ee0a0d63b317b17eb6c64a16a`; frozen hash
`392865e38eee8a4a6c0cf9edad2283348effa1cf1c7c421c63ab07a193c1cec8`), so bounded frame and stale
reference semantics remain structurally aligned. WP10's extra policy limits, exact scope binding,
freshness gates, revision floors, bounded stores, condition polling and separate effect evidence are
preserved. No unbounded queue, device/native capture, network or external-service behavior was added.

## Coverage and deterministic sources

`tests/observation_vectors.rs` contains one integration test per source vector plus bounded-store,
manifest, and platform-seam tests. `tests/check_vectors.py` performs standard-library JSON and
arithmetic checks plus source-boundary checks for the integrated dependency path and shared WP1
effect enum, without Cargo or external services.

| Source vector | Deterministic coverage |
| --- | --- |
| `frame-backpressure.json` | Newest-frame preference, bounded queue, newest preview, slow-consumer drops and exact ranges. |
| `frame-credit-generation.json` | New credit generation invalidates old tokens; credit exhaustion is counted. |
| `frame-discontinuity-teardown.json` | Discontinuity clears old frames; fenced teardown invalidates tokens and rejects late frames. |
| `ui-stale-ref-identity.json` | Stable identity survives geometry change; revision and invalidation make references stale. |
| `freshness-effect-confirmation.json` | Fresh satisfaction confirms; stale evidence cannot confirm; contradiction and deadline remain distinct. |
| `bounded-control-lanes.json` | Observer/media queue pressure does not consume reserved control capacity; fence priority and heartbeat coalescing. |
| `sensitive-artifacts-temporal.json` | Separate grants, explicit remote permission, clock/generation/transform consistency and expiry. |
| `remote-observation-default-deny.json` | Default deny, explicit class grant, dual authorization for sensitive content and revocation. |

Additional direct tests cover bounded UI snapshot/invalidation history, state-stream eviction,
artifact record limits and scope revocation, surface ownership, and manifest completeness. The codec,
GPU and surface traits are authored API seams; no native implementation or execution is claimed.

## Lightweight validation

The refresh intentionally excludes `cargo build`, `cargo test`, `cargo clippy` and other heavy
commands. Accordingly, the Rust integration tests are authored but **not compiled or executed** here.

Permitted lightweight checks:

```sh
rustfmt --edition 2024 --check crates/mgo-observation/src/*.rs crates/mgo-observation/tests/observation_vectors.rs
python3 -I crates/mgo-observation/tests/check_vectors.py
git diff --check
```

`rustfmt --check` verifies parsing/formatting, not Rust type correctness. The Python checker validates
JSON shape, deterministic arithmetic and textual source boundaries, not execution of the Rust state
machines. Exact command outputs, final file hashes and remaining gaps are recorded in
`docs/reports/wp10-frozen-wp1-refresh-2026-12-06.md` and
`docs/observation/wp10-file-manifest-sha256.txt`.

## Integration deltas and remaining gaps

1. `crates/mgo-observation/Cargo.toml` now depends on integrated `../mgo-core`, not a sibling worktree
   path. No root workspace or lockfile was added; integration must place this crate beside `mgo-core`.
2. WP10 owns the crate manifest as necessary observation-specific build metadata, in addition to the
   requested `src/` and observation-specific tests/docs.
3. Frozen WP1 shared contracts are reused unchanged. Effect confirmation shares WP1's enum and
   validation rules while remaining a separate observation result; it does not alter WP1
   `OperationResult`.
4. **Cargo compile/type correctness remains unverified** because Cargo build/test/clippy were
   prohibited. The newly required frozen result fields and shared enum are source-aligned but not
   compiled in this workspace.
5. **Real media capability remains unverified**: no native capture, codecs, GPU/surface adapters,
   device access, UI, transport, persistent store or runtime dispatcher was implemented or exercised.
6. Runtime placement, actual sensitive payload storage, remote transport, scheduling and authority
   enforcement remain integration work.
