# WP2 lightweight validation report

Validation date: 2026-12-06.

## Commands run

From the worktree root:

```sh
rustfmt --edition 2021 --check crates/mgo-conformance/src/*.rs crates/mgo-conformance/tests/conformance.rs
python3 -I crates/mgo-conformance/tools/check_vectors.py
python3 -I crates/mgo-conformance/tools/generate_vectors.py
```

The regeneration command was bracketed by SHA-256 reads of `vectors/manifest.json` to verify deterministic output.

## Results

- `rustfmt --check`: passed with no output.
- Vector/schema/hash/mock-only checker: passed with zero violations.
- Text hygiene: passed; the checker scanned 42 text files and 16,466 lines for whitespace damage, invalid UTF-8, NUL bytes, missing final newlines, and conflict markers.
- Static mock-only scan: passed; the checker scanned 13 Rust source files and 6,299 lines for real transport, process, native API, FFI, and unsafe-code usage.
- Deterministic vector regeneration: passed with an identical manifest hash before and after.

Exact checker output:

```json
{
  "adapter_invocations": 160,
  "cases": 634,
  "directions": 4,
  "effect_delivery_rows": 35,
  "fixture_files": 4,
  "fixtures": 8,
  "historical_rows": 198,
  "isolation_sentinels": 20,
  "mock_only": true,
  "ok": true,
  "parity_groups": 32,
  "retry_rows": 30,
  "rust_files_scanned": 13,
  "rust_lines_scanned": 6299,
  "scenario_sentinels": 17,
  "schema": "mgo.conformance.vector.v1",
  "text_files_scanned": 42,
  "text_lines_scanned": 16466,
  "transfer_crash_boundaries": 22,
  "transfer_import_faults": 10,
  "vector_files": 13,
  "violations": 0
}
```

Exact deterministic-regeneration result:

```text
manifest_before=d1deccb4b642050338752c12f0c57c44c5626af93669f3bdca90276f0c068f83
manifest_after=d1deccb4b642050338752c12f0c57c44c5626af93669f3bdca90276f0c068f83
deterministic=true
```

## Explicitly deferred

- No Cargo build, test, or clippy command was run, as required for WP2; the global heavy slot remains reserved for WP1 integration.
- The Rust harness tests in `tests/conformance.rs` and the Rust binary were therefore written but not executed in this phase.
- Rust compile/type correctness received manual review only; it is not claimed as build-verified.

## Contract snapshot and integration note

The exact WP1 files used are recorded in `wp1-used-contract-snapshot.sha256`. The revised architecture hash is recorded in `architecture-used-snapshot.sha256`. Observed live WP1 drift and the required integration decision are recorded in `wp1-live-delta.md`; WP2 did not silently chase the changing WP1 workspace.
