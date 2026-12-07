# WP1 shared domain/protocol contract freeze

Date: 2026-12-06

Disposition: **frozen at the WP1 source/contract level**.

This is the coordinator freeze record for item 87. It approves only the exact WP1 candidate identified below. It does not approve or establish runtime dispatcher, transport, persistent-store, platform-adapter, UI, integrated-build, or real-device capability.

## Frozen identity

| Artifact | SHA-256 |
|---|---|
| Accepted Phase 1 architecture | `c3737d259976c0c79e1aff7fd144d1b1ae00c0e92ae6b4403473344e6fccc2cf` |
| WP1 exact file-set manifest | `3a0a0871fdeaccb96c780c75a5f943b0575af9e543016abe61580977bd848482` |
| WP1 changed-file list | `ffaad820003615d67f6a7aa63e2c625b8e6f3df28f85284e5ffb7a65b783a12b` |
| Canonical `crates/mgo-core/src/peer_ports.rs` | `dcc9535cd53af293372af17d25a66e3f4c06f9e37d2e1aedf2ef09e6c27666b4` |
| Independent exact-SHA review | `ea800dcfa0a699afe4b60c6ea251ba40337e361f6023468c3a1e9f16fed41f04` |

Manifest: `docs/reviews/wp1-final-file-set-sha256.txt` in `~/orca/workspaces/mgo/wp1-phase1-domain-wire-impl`.

The manifest contains 174 unique files. The changed-file list contains 38 unique current hash entries: 18 added, 20 changed, 0 removed. Coordinator and independent reviewer verified every listed hash with no drift before/after review.

Independent review report: `~/orca/workspaces/mgo/wp1-final-independent-review/docs/reviews/wp1-second-remediation-fixes-independent-review.md`.

Review verdict: **ready to freeze — no remaining WP1 source/contract blocker identified**.

## Evidence accepted for this freeze

- `cargo fmt --all -- --check`: exit 0.
- `cargo test --workspace`: exit 0; 116 passed, 0 failed.
- `cargo clippy --workspace --all-targets -- -D warnings`: exit 0.
- Phase 1 vector checker: exit 0; 18 vectors passed.
- Deterministic vector regeneration: exit 0; vector manifest SHA-256 `231889e8b6c4d02b7bbd8d00bd416d087f300ddb2da523efd297d3b2eaa06c2c` identical before/after.
- Independent reviewer reran the read-only vector checker and verified exact filesystem membership, retained gate metadata, and raw logs.

The WP2 checker was rerun against this candidate and failed on WP2's own `typed.discover_targets.request_limit.100` row because its checker permits only `{0, 1, 1024, 1025}`. That downstream checker/vector inconsistency is tracked by item 99 and is not represented as a WP1 vector pass. Item 87's checker-rerun obligation is satisfied with this disclosed result.

## Non-blocking caveats retained

1. The source-ledger transition clock is a documented caller obligation, not a separately typed or attested clock in WP1. Runtime implementers must source authorization, activation and observation timestamps from that clock or use an explicit causal token; independent peer wall clocks are not valid causal evidence.
2. `reports/raw/wp1-second-remediation-fixes-worker-done-20261206.txt` is stale and incorrectly says 173 manifest entries and contains superseded artifact hashes. It is retained only as historical output. The authoritative count is 174 and the authoritative hashes are the manifest, changed list, provenance JSON, gate metadata and raw logs verified above.

## Downstream rules

- WP2, WP3, WP4b and later integration work must consume this exact manifest and canonical peer seam.
- Downstream workers must not edit the frozen WP1 implementation workspace.
- Any later WP1 source/contract change creates a new candidate, requires a new exact manifest and independent review, and does not silently inherit this freeze.
- Mock/vector evidence is not device evidence. No real-device capability is claimed.

Item 87 may be marked Done on the basis of this record. Downstream WP2 refresh and WP3/WP4b seam propagation remain separate work.

## 2026-12-07 — scope on merged master (owner decision, item 169 / e3219)

The rules and hashes above identify the exact WP1 candidate accepted on December 6. On merged `master`, the per-file manifest is a historical snapshot, **not a gate**. Do not refresh it or report matching its hashes as a passing check.

Continue comparing each change with its actual base on the Phase 1 contract paths: `crates/mgo-core/src/phase1`, `crates/mgo-protocol/src/phase1`, `crates/mgo-core/src/peer_ports.rs`, `crates/mgo-protocol/test-vectors`, `crates/mgo-core/tests`, and `crates/mgo-protocol/tests`. This decision does not waive contract compatibility or independent review.
