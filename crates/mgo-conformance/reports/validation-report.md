# WP2 deterministic mock/conformance lightweight validation report

Validation date: 2026-12-06.

## Authoritative input verification

The frozen WP1 manifest and every listed file were checked read-only from the authoritative WP1 candidate:

```text
manifest_sha256=3a0a0871fdeaccb96c780c75a5f943b0575af9e543016abe61580977bd848482
verified=174 total=174 mismatches=0
changed_list_sha256=ffaad820003615d67f6a7aa63e2c625b8e6f3df28f85284e5ffb7a65b783a12b
changed_list_entries=38 (18 added, 20 changed, 0 removed)
peer_seam=crates/mgo-core/src/peer_ports.rs
peer_seam_sha256=dcc9535cd53af293372af17d25a66e3f4c06f9e37d2e1aedf2ef09e6c27666b4
freeze_record_sha256=11d7e5cdf8c1609dac893f38b131f527df21cb4ba0fd59da70ef3fcd5e47bcb0
```

The active WP2 snapshot at `reports/wp1-used-contract-snapshot.sha256` is byte-for-byte identical to the frozen manifest. The two authoritative architecture hashes are recorded in `reports/architecture-used-snapshot.sha256`.

## Commands and deterministic regeneration

Permitted checks run from the worktree root:

```sh
rustfmt --edition 2021 --check crates/mgo-conformance/src/*.rs crates/mgo-conformance/tests/conformance.rs
python3 -I crates/mgo-conformance/tools/generate_vectors.py
python3 -I crates/mgo-conformance/tools/check_vectors.py
git diff --check
```

The vector generator was bracketed by SHA-256 reads of `vectors/manifest.json`:

```text
manifest_before=60db59e9510eae37a5cf19b446518ada85447941b2e4582160b03bf3d3e869ea
manifest_after=60db59e9510eae37a5cf19b446518ada85447941b2e4582160b03bf3d3e869ea
deterministic=true
```

## Results

- Rust formatting check passed with no formatting diff.
- Deterministic vector generation and the vector/schema/hash/mock-only checker passed with zero violations.
- The checker validated 976 cases across 15 vector files; 25 typed-operation rows; 18 target-result semantic rows (6 valid, 12 invalid); 72 activation-status table rows; and 21 second-remediation rows.
- Additional checked coverage: 198 historical taxonomy rows (20 valid, 178 invalid); 70 effect/delivery/evidence rows; 135 retry decisions (15 normative-ready, 120 recovery/incomplete-active); 22 transfer crash boundaries; 10 transfer import faults; 160 adapter invocations; and 20 isolation sentinels.
- Static mock-only scan passed: 16 Rust files and 9,289 lines scanned. Text hygiene passed: 66 text files and 28,044 lines scanned. Both scans reported zero violations.
- `git diff --check` passed; the checker’s explicit whitespace/conflict-marker scan covers untracked files as well.

Exact checker result:

```json
{
  "activation_status_table_rows": 72,
  "adapter_invocations": 160,
  "architecture_snapshot_files": 2,
  "cases": 976,
  "contract_snapshot_files": 174,
  "directions": 4,
  "duplicate_known_field_rows": 6,
  "effect_delivery_evidence_rows": 70,
  "effect_delivery_rows": 70,
  "final_semantic_rows": 18,
  "fixture_files": 4,
  "fixtures": 8,
  "historical_invalid_rows": 178,
  "historical_rows": 198,
  "historical_valid_rows": 20,
  "isolation_sentinels": 20,
  "mock_only": true,
  "normative_ready_retry_rows": 15,
  "ok": true,
  "pairing_aware_harness_rows": 5,
  "parity_groups": 32,
  "public_bound_rows": 17,
  "recovery_retry_rows": 120,
  "retry_decisions": 135,
  "retry_rows": 135,
  "rust_files_scanned": 16,
  "rust_lines_scanned": 9176,
  "scenario_sentinels": 29,
  "schema": "mgo.conformance.vector.v1",
  "second_remediation_rows": 21,
  "target_result_semantic_rows": 18,
  "target_result_valid_rows": 6,
  "text_files_scanned": 66,
  "text_lines_scanned": 27940,
  "transfer_crash_boundaries": 22,
  "transfer_import_faults": 10,
  "typed_operation_rows": 25,
  "vector_files": 15,
  "violations": 0
}
```

## Historical-to-current case arithmetic

The preserved pre-refresh suite had 861 cases. The frozen-contract refresh adds 4 restored typed-boundary cases, 18 target-result cases, 72 activation status/recovery/receipt combinations, and 21 second-remediation cases, yielding `861 + 4 + 18 + 72 + 21 = 976`. Historical reports and manifests remain under `reports/history/`; they are not rewritten as if they had always described this frozen WP1 identity.

## Explicitly deferred

- No Cargo build, test, or clippy command was run; the global heavy slot remains reserved for WP1 integration.
- Rust compile/type correctness is not claimed as build-verified; the Rust files received manual review and formatting validation only.
- This report does not mark WP1 item 99 or any other task item done, and does not claim freeze or device capability.
- Real transport, process, native API, FFI, unsafe code, device, credential, network, and external-service behavior remain out of scope; all added checks are in-memory mocks.
