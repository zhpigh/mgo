# WP2 final-contract lightweight validation report

Validation date: 2026-12-06.

## Authoritative input verification

The final WP1 manifest and every file it names were verified read-only from the authoritative WP1 candidate:

```text
manifest_sha256=3d30270728e7c674f682eea3b81aebfffe916378fe8cbfaf8c473426b838f935
verified=116 total=116 mismatches=0
```

The active WP2 copy in `reports/wp1-used-contract-snapshot.sha256` is byte-for-byte identical to that final manifest. The two authoritative architecture hashes are recorded in `reports/architecture-used-snapshot.sha256`.

## Commands run

From the worktree root:

```sh
rustfmt --edition 2021 --check crates/mgo-conformance/src/*.rs crates/mgo-conformance/tests/conformance.rs
python3 -I crates/mgo-conformance/tools/generate_vectors.py
python3 -I crates/mgo-conformance/tools/check_vectors.py
git diff --check
```

The regeneration command was bracketed by SHA-256 reads of `vectors/manifest.json` to verify deterministic output.

## Results

- `rustfmt --check`: passed with no output.
- Vector/schema/hash/mock-only checker: passed with zero violations.
- Text hygiene: passed; the checker scanned 50 text files and 21,478 lines for whitespace damage, invalid UTF-8, NUL bytes, missing final newlines, and conflict markers.
- Static mock-only scan: passed; the checker scanned 14 Rust source files and 7,292 lines for real transport, process, native API, FFI, unsafe-code, device, credential, network, and external-service usage.
- Deterministic vector regeneration: passed with an identical manifest hash before and after.
- `git diff --check`: passed with no output. Because the crate is untracked, the checker's explicit whitespace/conflict-marker scan supplies the new-file coverage that `git diff --check` cannot provide.

Exact deterministic-regeneration result:

```text
manifest_before=954c5c644e0e02e45aba7dd6d4f548f0aee0a6e428806522896dc43b1c1fea0d
manifest_after=954c5c644e0e02e45aba7dd6d4f548f0aee0a6e428806522896dc43b1c1fea0d
deterministic=true
```

The preserved pre-refresh manifest hash is `d1deccb4b642050338752c12f0c57c44c5626af93669f3bdca90276f0c068f83`.

Exact checker output:

```json
{
  "adapter_invocations": 160,
  "architecture_snapshot_files": 2,
  "cases": 807,
  "contract_snapshot_files": 116,
  "directions": 4,
  "effect_delivery_evidence_rows": 70,
  "effect_delivery_rows": 70,
  "final_semantic_rows": 6,
  "fixture_files": 4,
  "fixtures": 8,
  "historical_invalid_rows": 178,
  "historical_rows": 198,
  "historical_valid_rows": 20,
  "isolation_sentinels": 20,
  "mock_only": true,
  "normative_ready_retry_rows": 45,
  "ok": true,
  "parity_groups": 32,
  "recovery_retry_rows": 90,
  "retry_decisions": 135,
  "retry_rows": 135,
  "rust_files_scanned": 14,
  "rust_lines_scanned": 7292,
  "scenario_sentinels": 29,
  "schema": "mgo.conformance.vector.v1",
  "text_files_scanned": 50,
  "text_lines_scanned": 21478,
  "transfer_crash_boundaries": 22,
  "transfer_import_faults": 10,
  "typed_operation_rows": 21,
  "vector_files": 14,
  "violations": 0
}
```

## Historical-to-final count delta

| Metric | Preserved historical WP2 evidence | Refreshed final-contract evidence |
|---|---:|---:|
| Vector suites | 13 | 14 |
| Cases | 634 | 807 |
| Historical taxonomy rows | 198 | 198 |
| Effect/delivery/evidence rows | 35 | 70 |
| Retry rows | 30 | 135 |
| Normative ready-state retry rows | Not separately recorded | 45 |
| Recovery retry rows | Not separately recorded | 90 |
| Typed discovery/audit rows | 0 | 21 |
| Final semantic rows | 0 | 6 |
| Critical scenario sentinels | 17 | 29 |
| Transfer crash boundaries | 22 | 22 |
| Transfer import faults | 10 | 10 |
| Adapter parity invocations | 160 | 160 |
| Isolation sentinels | 20 | 20 |

The arithmetic is `634 - 35 - 30 + 70 + 135 + 21 + 6 + 6 = 807`. Historical evidence remains under `reports/history/` and is not rewritten as if it had always targeted the final WP1 snapshot.

## Explicitly deferred

- No Cargo build, test, or clippy command was run, as required for WP2; the global heavy slot remains reserved for WP1 integration.
- The Rust harness tests in `tests/conformance.rs` and the Rust binary were therefore refreshed but not executed in this phase.
- Rust compile/type correctness received manual review and formatting validation only; it is not claimed as build-verified.
- WP1 item 87 remains **In progress**. This report does not mark item 87 or any task item done.
- Real transport, process, native API, FFI, unsafe code, device, credential, network, and external-service behavior remain out of scope; all added checks are in-memory mocks.
