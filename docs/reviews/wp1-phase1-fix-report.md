# WP1 Phase 1 contract fixes

Status: item 87 remains **In progress**.

Scope: fixes for review findings F1–F3 in this existing implementation worktree only. Evidence baseline: architecture SHA-256 `57de65cbfd8f09b05b31116b9f74664c03f2c7ed7cf1d25aef42043c2ab7e0c0`; implementation HEAD `1b10bbe5661cf3290ed180b661acf9483dd52b1a`; original 33-file manifest SHA-256 `d185f19cf05e610e0bcddae51f90a53858fdc4ffaef063a72f33d498c6f7d5e6`.

## Changes by finding

### F1 — result/dispatch consistency

- `crates/mgo-core/src/phase1/result.rs`: `OutcomeUnknown` now requires `outcome=unknown` and rejects `was_dispatched=false`; `was_dispatched=true` requires `dispatched_at`, and a `dispatched_at` value is accepted only with `was_dispatched=true`.
- Backend `EvidenceReference` remains optional, matching the existing result schema and valid `unknown_outcome` vector; dispatch uncertainty remains the tri-state `null` value rather than a fourth encoding.
- `crates/mgo-core/tests/phase1_contract.rs`: added a table-driven test covering all three dispatch values, evidence present/absent, and valid/invalid timestamp combinations.

### F2 — strict closed wire objects

- Added `deny_unknown_fields` to the protocol envelopes and tagged request/response/event types in `crates/mgo-protocol/src/phase1/envelope.rs`, and to the relevant serialized Phase 1 domain structs/enums and custom-deserialization representation structs under `crates/mgo-core/src/phase1/`.
- Transparent scalar newtypes, scalar-only untagged representations, and non-wire manual types were intentionally left without object unknown-field attributes.
- `crates/mgo-protocol/tests/phase1_wire.rs`: added raw JSON deserialization tests that inject an unknown field at the request, response, and event envelope levels and at nested wire-object levels, asserting rejection rather than silent discard.
- Duplicate-key rejection is **not claimed or tested**: this deliverable has no actual framing/parser boundary, and the ADR leaves daemon IPC framing outside WP1.

### F3 — exact claim-scoped mock authority

- `crates/mgo-core/tests/phase1_contract.rs`: the mock authority now validates every operation against one configured current `ClaimScope` with `validate_claim_handle` before any ledger access.
- Added ledger-access instrumentation and snapshot comparison. Rejection tests cover changed OS user, daemon instance, transport generation, OS session, device, claim ID, and claim epoch across reserve, dispatch-intent, receipt, completion, lookup, and reconcile; each rejected operation is proven to leave both the access count and ledger contents unchanged.
- Successor authorization is explicit and limited to the same device/OS-user namespace with strictly advancing claim epoch and transport generation. Tests reject unauthorized successors, stale prior handles after an authorized handoff, namespace changes, and non-advancing generations while preserving retained-key duplicate behavior after the authorized transition. This is mock contract evidence only, not a durable authority implementation.

## Changed deliverable manifest

The new exact SHA-256 manifest for the 15 changed code/test deliverables is:

`docs/reviews/wp1-phase1-fix-manifest-sha256.txt`

Manifest file SHA-256:

`0d0977be81341894a16aee1135430161bb895e57353af76549d4ce863644c3ea`

The manifest covers the changed implementation/test files only; this report and the manifest itself are administrative deliverables and are not self-hashed into it.

## Checks actually run

- `rustfmt --edition 2021 --check` on all 15 changed Rust files: exit 0, no output.
- `python3 -I crates/mgo-protocol/test-vectors/phase1/check_vectors.py crates/mgo-protocol/test-vectors/phase1`: all ten vectors passed; final output `ok 10 Phase 1 vectors`.
- Read-only `python3 -I` JSON parse check over all Phase 1 vector JSON files: `json-parse-check: PASS (11 files)`.
- Read-only `python3 -I` manifest verification: `changed-file-manifest-check: PASS (15 entries)`.
- Read-only report-content check for the required status, hash, and non-claim statements: `report-content-check: PASS`.
- Read-only `python3 -I` Serde/static strictness audit: `serde-static-audit: PASS (125 derived deserializers; scalar untagged exception only)`.
- `git diff --check`: exit 0, no output.
- Read-only whitespace check over the changed untracked Rust files: `untracked-rust-whitespace-check: PASS (15 changed files)`.
- Baseline hash comparison and scope audit: `baseline-scope-audit: PASS (15 changed, 18 unchanged; no out-of-scope files)`.
- `shasum -a 256 docs/reviews/wp1-phase1-fix-manifest-sha256.txt`: `0d0977be81341894a16aee1135430161bb895e57353af76549d4ce863644c3ea`.

No Cargo build, test, clippy, `just check`, or other heavy validation was run. The added Rust tests were statically reviewed and formatted but were not compiled or executed.

## Unresolved and non-claims

- Integrated Rust build/test evidence remains unavailable under the task constraints and the known missing Phase 0 workspace/crate-root prerequisites.
- No duplicate-key rejection, integration, freeze readiness, durable authority behavior, or real-device capability is claimed.
- No architecture, Phase 0 manifest/crate root, Cargo.lock, CI, adapter, UI, or unrelated file was changed; all 18 unchanged original deliverables were preserved. No tracked changes, commit, push, merge, release, cleanup, device access, credential access, network access, or external-service access occurred.
