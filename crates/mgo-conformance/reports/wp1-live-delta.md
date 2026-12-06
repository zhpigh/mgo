# WP1 frozen-contract delta observed during WP2

WP2 works only in the existing WP2 workspace and did not edit the WP1 candidate or any sibling workspace. The earlier paused suite and its evidence are preserved under `reports/history/`; they are not represented as final coverage for this frozen identity.

## Authoritative frozen WP1 snapshot

The active input is an exact copy of:

`/Users/zhanping/orca/workspaces/mgo/wp1-phase1-domain-wire-impl/docs/reviews/wp1-final-file-set-sha256.txt`

- Manifest SHA-256: `3a0a0871fdeaccb96c780c75a5f943b0575af9e543016abe61580977bd848482`
- Unique manifest files: 174; verification: 174/174 matched, zero mismatches
- Changed-list SHA-256: `ffaad820003615d67f6a7aa63e2c625b8e6f3df28f85284e5ffb7a65b783a12b`
- Changed-list entries: 38 (18 added, 20 changed, 0 removed)
- Canonical peer seam: `crates/mgo-core/src/peer_ports.rs`
- Peer-seam SHA-256: `dcc9535cd53af293372af17d25a66e3f4c06f9e37d2e1aedf2ef09e6c27666b4`
- Freeze-record SHA-256: `11d7e5cdf8c1609dac893f38b131f527df21cb4ba0fd59da70ef3fcd5e47bcb0`
- Active WP2 copy: `reports/wp1-used-contract-snapshot.sha256`

The authoritative architecture inputs remain recorded verbatim in `reports/architecture-used-snapshot.sha256`.

## Frozen contract coverage delta

| Area | Previous suite/evidence | Frozen-contract suite |
|---|---:|---:|
| Total conformance cases | 861 | 976 |
| Vector suites | 14 | 15 |
| Typed operation rows | 21 | 25 |
| Target-result semantics | Not present for this identity | 18 (6 valid, 12 invalid) |
| Activation status/recovery/receipt table | Not present | 72 (4 statuses × 9 recovery actions × 2 receipt-presence states) |
| Second-remediation contract rows | Not present | 21 |
| Historical taxonomy rows | 198 | 198 (20 valid, 178 invalid) |
| Effect/delivery/evidence rows | 70 | 70 |
| Retry decisions | 135 | 135 (15 normative-ready; 120 recovery/incomplete-active) |

The final count is `861 + 4 restored typed-boundary cases + 18 target-result cases + 72 activation-table rows + 21 second-remediation rows = 976`. The active deterministic vector-manifest SHA-256 is `60db59e9510eae37a5cf19b446518ada85447941b2e4582160b03bf3d3e869ea`.

The prior paused 861-case suite referenced blocked candidates and remains historical, not final, for this frozen WP1 identity. Its artifacts are retained under `reports/history/`.

## Integration boundary

- The WP1 workspace is read-only for this task; no WP1 or sibling workspace edits were made.
- No Cargo build, test, or clippy command was run. Compile/type correctness is not claimed as build-verified; the Rust harness received manual review and rustfmt validation only.
- This work does not mark item 99 done and does not claim freeze or device capability.
- Real transport, process, native API, FFI, unsafe code, device, credential, network, and external-service behavior are explicitly out of scope; all new behaviors are mock-only.
