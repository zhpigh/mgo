# Phase 1 contract test vectors

These deterministic vectors exercise the shared domain/wire contract without a
device, daemon, broker, adapter, durable store, network, or external service.
They are contract/mock evidence only and must not be presented as platform
capability claims.

## Vector catalog

| File | Scenario |
|---|---|
| `canonical-action.json` | Canonical JSON bytes, SHA-256, generation independence, typed wait/postcondition/held-input fields, redacted audit record |
| `result-taxonomy.json` | Explicit unknown outcome and rejection of dispatched/fenced/not-dispatched combinations |
| `operation-result-matrix.json` | All 198 historical state/outcome/dispatch rows (20 valid, 178 invalid), all 70 effect/delivery/evidence compatibility rows, and independent adapter-dispatch/backend-delivery rows |
| `target-result-semantics.json` | Full target-general result semantics without phone identity, including observation evidence, effect/delivery equivalence, required independent lease invalidation, optional timestamps, and missing-field rejection |
| `delivery-retry-matrix.json` | All 135 retry decisions, including the 15 normative ready-state rows and 120 incomplete/active recovery rows |
| `domain-scope-matrix.json` | Both deployment modes, all four control directions, target-kind constraints, pairing/principal context, reconnect-generation rules |
| `authority-transfer-matrix.json` | Host Claim Authority → Phone Resident Authority and the reverse, single-owner phases, crash boundaries, import faults, alias continuity, unknown preservation, no same-key redispatch |
| `idempotency-generation-conflict.json` | Authority/target/actor/key identity normalized across session/claim/transport generations, reconnect duplicates, canonical-hash conflict |
| `interface-peer-matrix.json` | MCP/CLI/Skill/custom-script/SDK negotiation, native-policy capability disclosure, closed interface errors, pairing/revocation/reconnect and runtime-attested principal boundaries |
| `discovery-audit-matrix.json` | Typed discovery and audit-summary request/response limits and rejection cases, independent of runtime events |
| `boundary-validation-matrix.json` | Public domain, peer, transfer, and wire bounds plus duplicate-known-field rejection |
| `frame-credit-drop.json` | Bounded frame credits and explicit drop accounting |
| `ui-tree-invalidation.json` | UI reference scope, revision, expiry, and invalidation |
| `version-negotiation.json` | Same-major overlap, highest common minor, fail-closed mismatch |
| `stale-claim-session-fence.json` | Independent stale claim, session, and fence rejection |
| `human-credential-replay-scope.json` | Atomic one-time human credential use and exact-scope rejection |
| `emergency-fence-only.json` | Fence-only emergency behavior and fail-closed audit admission |
| `privacy-redaction.json` | Text/key redaction and default coordinate omission |

`manifest.json` records the SHA-256 of every vector file except itself. The
focused Rust tests are in `crates/mgo-core/tests/phase1_contract.rs`,
`crates/mgo-core/tests/phase1_rescope.rs`,
`crates/mgo-core/tests/phase1_interface.rs`, and
`crates/mgo-protocol/tests/phase1_wire.rs`.

## Deterministic regeneration

Regenerate the domain matrices and manifest with the standard library only:

```sh
python3 -I crates/mgo-protocol/test-vectors/phase1/generate_phase1_matrices.py
```

The generator uses fixed ordering and UTF-8 JSON with two-space indentation and a
final newline. A before/after manifest hash comparison is the determinism check.

## Lightweight checker

```sh
python3 -I crates/mgo-protocol/test-vectors/phase1/check_vectors.py \
  crates/mgo-protocol/test-vectors/phase1
```

The checker verifies JSON parsing, vector schema markers, canonical bytes and
SHA-256, every historical result row, every effect/delivery evidence row,
independent adapter dispatch and backend delivery, every target-general result
case and required field, every retry row, deployment/direction/remote-scope
constraints, both transfer orientations and recovery boundaries, idempotency
normalization, interface and peer lifecycle parity, typed discovery/audit limits,
public bounds and duplicate-field rejection, credit/drop invariants, UI-reference
scope and expiry, version negotiation, stale-generation patches, human
replay/scope rules, emergency fence-only behavior, privacy redaction, and manifest
completeness/hashes. It does not invoke Cargo or contact a device.

Rust build/test remains a designated-integrator step in the integrated Phase 0
workspace. Passing these vectors proves deterministic contract/mock behavior,
not real-host or real-device capability.
