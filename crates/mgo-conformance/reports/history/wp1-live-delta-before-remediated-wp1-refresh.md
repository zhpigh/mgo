# WP1 final-snapshot delta observed during WP2

WP2 did not edit the WP1 candidate or any shared runtime/peer workspace. The historical 33-file WP2 input was preserved before this refresh; it is not presented as the final contract.

## Authoritative final WP1 snapshot

The active input is an exact copy of:

`/Users/zhanping/orca/workspaces/mgo/wp1-phase1-domain-wire-impl/docs/reviews/wp1-final-file-set-sha256.txt`

- Manifest SHA-256: `3d30270728e7c674f682eea3b81aebfffe916378fe8cbfaf8c473426b838f935`
- Manifest rows: 116
- Verification: 116/116 files matched; zero mismatches
- Active copy: `reports/wp1-used-contract-snapshot.sha256`

The authoritative architecture inputs are:

| Architecture file | SHA-256 |
|---|---|
| `docs/architecture/phase1-system-architecture.md` | `c3737d259976c0c79e1aff7fd144d1b1ae00c0e92ae6b4403473344e6fccc2cf` |
| `docs/architecture/phase1-work-packages-and-dag.md` | `a5f2d349dbb0a9b5e59b1044ed5c2b0584162f1a35c2cddaea32ebe44bcf8fe5` |

These are recorded verbatim in `reports/architecture-used-snapshot.sha256`.

## Historical evidence retained

The following files preserve the exact pre-refresh WP2 evidence:

- `reports/history/wp1-used-contract-snapshot-before-final-wp1-refresh.sha256`
- `reports/history/vector-manifest-before-final-wp1-refresh.json`
- `reports/history/validation-report-before-final-wp1-refresh.md`
- `reports/history/wp1-live-delta-before-final-wp1-refresh.md`
- `reports/history/coverage-map-before-final-wp1-refresh.md`
- `reports/history/changed-files-before-final-wp1-refresh.sha256`

The historical WP2 vector manifest hash was `d1deccb4b642050338752c12f0c57c44c5626af93669f3bdca90276f0c068f83`. That evidence describes 13 suites and 634 cases against the earlier snapshot and remains historically accurate as such.

## Final-contract refresh delta

| Area | Historical WP2 evidence | Final WP1-aligned WP2 evidence |
|---|---|---|
| Effect/delivery/evidence matrix | 35 rows | 70 rows (7 effects × 5 deliveries × 2 evidence states) |
| Retry matrix | 30 rows | 135 rows (5 deliveries × 3 key modes × 3 transfer stages × 3 destination states) |
| Retry partition | Not separately recorded | 45 normative ready-state rows and 90 recovery rows |
| Typed discovery/audit operations | Absent | 21 typed rows plus Rust mock checks |
| Secret proof | Absent | Redacted `SecretProof` with authenticated-peer-only exposure |
| Remote principal mapping | General WP4b ownership sentinels only | Runtime-attested `PeerAuthorityHook`; caller assertion is audit-only; missing evidence fails closed |
| Transfer lineage | Single mock lineage | One stable lineage with distinct source/destination target IDs |
| Destination `active` | General non-dispatch phase | Explicit retained-key-status-only check |
| Missing alias | General transfer failure | Explicit `transfer_incomplete`; never treated as a new operation |
| Lost activation acknowledgment | Destination remains active | Durable receipt resolves acknowledgment with one activation commit and no source/destination dispatch revival |
| Import authentication | All faults labeled incomplete | `unauthenticated` is `transfer_rejected`; other final import faults are `transfer_incomplete` |
| Historical taxonomy | 198 rows | Preserved unchanged: 20 valid and 178 invalid |

The refreshed suite has 14 vector files and 807 cases. Its deterministic manifest SHA-256 is `954c5c644e0e02e45aba7dd6d4f548f0aee0a6e428806522896dc43b1c1fea0d`.

## Remaining integration deltas

- WP1 item 87 remains **In progress** in the authoritative final implementation report. This refresh does not mark it or any task item done.
- WP1's report records an earlier WP2 checker pass against the historical 634-case suite. That pass is preserved as historical evidence and is not a claim that the earlier suite already covered the final 70/135 matrices.
- The Rust harness and integration tests were refreshed and format-checked, but no Cargo build, test, or clippy command was run in WP2. Compile/type correctness is therefore not claimed as build-verified.
- Real transport, process, native API, FFI, unsafe code, device, credential, network, and external-service behavior remain explicitly out of scope. The new seam checks are in-memory mocks only.
- The canonical peer seam remains `crates/mgo-core/src/peer_ports.rs`; final WP1 records its SHA-256 as `f28bb13c4048324eb23db187a9c9e8a2b2c9ef400f66c9224875583aa1d049b0`. WP2 does not modify or supersede it.
