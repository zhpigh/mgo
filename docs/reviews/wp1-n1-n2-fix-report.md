# WP1 N1/N2 follow-up fix report

Status: item 87 remains **In progress**.

Scope: the two Important findings from the independent WP1 post-fix re-review, fixed only in `/Users/zhanping/orca/workspaces/mgo/wp1-phase1-domain-wire-impl`. Evidence baseline: architecture SHA-256 `57de65cbfd8f09b05b31116b9f74664c03f2c7ed7cf1d25aef42043c2ab7e0c0`; prior 15-file changed-manifest SHA-256 `0d0977be81341894a16aee1135430161bb895e57353af76549d4ce863644c3ea`; implementation HEAD `1b10bbe5661cf3290ed180b661acf9483dd52b1a`.

## N2 — failed/unknown result validation

- `crates/mgo-core/src/phase1/result.rs:217`: `Failed + Unknown` now rejects `WasDispatched::False`. `Unknown` and `True` remain subject to the existing timestamp rules, and the existing `OutcomeUnknown` guard at `result.rs:238-241` is unchanged.
- `crates/mgo-core/tests/phase1_contract.rs:331`: added a 16-case table covering `Failed + Unknown` with `False`, `Unknown`, and `True`; evidence present/absent; missing or forbidden timestamps; timestamps before acceptance or after termination; and timestamps equal to the accepted/finished boundaries.
- `crates/mgo-protocol/tests/phase1_wire.rs:140`: added protocol response-validation coverage for the contradictory false-dispatch case, uncertain dispatch, proven dispatch with a timestamp, and invalid timestamp/evidence combinations.

## N1 — intent is not dispatch proof

- `crates/mgo-core/tests/phase1_contract.rs:461-588`: the mock authority now persists an `OriginalOperationScope` containing the full authenticated `ClaimScope`, original session ID, and original fence epoch alongside dispatch intent. The scope is validated against the authenticated handle, action, and session before ledger access.
- `crates/mgo-core/tests/phase1_contract.rs:770-840`: reconciliation requires that original scope and fails closed if it is missing or inconsistent. Intent-only recovery now produces `WasDispatched::Unknown` and `dispatched_at=None`. Only a backend receipt with `DispatchAcceptance::Accepted` promotes the result to `WasDispatched::True`, using the receipt's `observed_at`; other receipt acceptance values are not treated as dispatch proof. Receipt evidence is retained.
- Reconciled results use the persisted original session/claim/fence metadata, including when an authorized successor claim performs reconciliation. No `session-reconciled`, `claim-reconciled`, or fixed claim/fence metadata is fabricated.
- Removed the prior test assertion that dispatch intent equals proven dispatch. Added focused tests for intent-only crash recovery and retained lookup (`phase1_contract.rs:918`), receipt-backed timestamp/evidence recovery (`phase1_contract.rs:970`), and original-scope preservation across successor reconciliation (`phase1_contract.rs:1007`).

For an accepted receipt, its observation time is also used as the mock reconciliation terminal time so the existing `accepted_at <= dispatched_at <= finished_at` validation remains applicable; an invalid earlier receipt timestamp fails validation rather than being normalized.

## Follow-up changed-file manifest

The new exact SHA-256 manifest for the three code/test files changed by this follow-up is:

`docs/reviews/wp1-n1-n2-fix-manifest-sha256.txt`

Manifest file SHA-256:

`7be690d8617555bbd4f6ad6c38cb19930ea19c8f20c675e9a51523e0a7ab3a4d`

The manifest covers:

- `crates/mgo-core/src/phase1/result.rs`
- `crates/mgo-core/tests/phase1_contract.rs`
- `crates/mgo-protocol/tests/phase1_wire.rs`

This report and the manifest itself are administrative deliverables and are not self-hashed into the manifest.

## Checks actually run

- `shasum -a 256` on the frozen architecture and prior 15-file manifest: both matched the required baseline hashes.
- `shasum -a 256 -c docs/reviews/wp1-phase1-fix-manifest-sha256.txt` before editing: all 15 baseline entries reported `OK`.
- `rustfmt --edition 2021 --check` on the three follow-up Rust files: initial runs reported an unclosed delimiter and formatting diffs; after correction, the final run exited 0 with no output. This is a read-only formatting/syntax parse check, not compilation or test execution.
- `python3 -I crates/mgo-protocol/test-vectors/phase1/check_vectors.py crates/mgo-protocol/test-vectors/phase1`: passed; final output `ok 10 Phase 1 vectors`.
- Read-only `python3 -I` JSON parse over `crates/mgo-protocol/test-vectors/phase1/*.json`: passed; 11 files parsed.
- Read-only `python3 -I` comparison against the prior 15-file manifest: 15 entries checked, exactly three mismatches, and the mismatch set was exactly the three intended follow-up files; the other 12 baseline entries still matched.
- Read-only `python3 -I` whitespace/conflict-marker/final-newline check over the three follow-up Rust files: passed; three files.
- Read-only `rg` static check for fabricated reconciliation IDs and direct intent-to-dispatch promotion: passed; no matches.
- `git diff --check`: exited 0 with no output; all WP1 files remain untracked and there are no tracked modifications.
- `git rev-parse HEAD`: `1b10bbe5661cf3290ed180b661acf9483dd52b1a`.
- `shasum -a 256 -c docs/reviews/wp1-n1-n2-fix-manifest-sha256.txt`: all three entries reported `OK`.
- `shasum -a 256 docs/reviews/wp1-n1-n2-fix-manifest-sha256.txt`: returned `7be690d8617555bbd4f6ad6c38cb19930ea19c8f20c675e9a51523e0a7ab3a4d`, matching the value recorded above.
- Final read-only `python3 -I` report-content and five-file whitespace/conflict-marker/final-newline check: passed; the report contains the required N1/N2, test, non-claim, and manifest statements, and the report, manifest, and three Rust files are clean.

No Cargo build, test, clippy, `just check`, or other heavy validation was run. **The added Rust tests were not compiled or executed.**

## Preservation and non-claims

- The frozen architecture, prior F1/F2/F3 fixes, Phase 0 manifests/crate roots, Cargo.lock, CI, adapters, UI, and unrelated files were not changed. The baseline comparison confirmed that only the three intended files changed relative to the prior 15-file fix manifest.
- Duplicate-key rejection remains **unclaimed and untested** because WP1 has no framing/parser boundary.
- Integrated Rust build/test evidence, integration readiness, freeze readiness, durable production authority behavior, and real-device capability remain **unclaimed**. The known missing Phase 0 workspace/crate-root prerequisites remain for the designated integrator.
- No device, credential, network, or external-service access occurred. No commit, push, merge, release, cleanup, deletion, or pull request was performed.
