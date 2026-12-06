# mgo-conformance

Deterministic, mock-only Phase 1 conformance harness for the frozen WP1 domain/wire contract candidate and the two-mode/four-direction architecture.

## Boundary

- Every fixture and adapter is an in-memory fake with a visible `mock` marker.
- No source in this crate opens a socket, spawns a process, accesses a native API, reads a device or credential store, or calls a real adapter.
- Transfer and adapter digests use a deterministic FNV-1a-64 mock sentinel. They are explicitly non-cryptographic and are not production authentication.
- The crate does not modify WP1, root workspace membership, lockfiles, CI, architecture, platform adapters, UI, or peer internals.

## Layout

- `src/`: deterministic Rust fakes, validators, tables, transfer state machines, adapter parity, and suite runner.
- `fixtures/`: four independent JSON fixture sets containing eight targets.
- `vectors/`: fifteen JSON vector suites containing 976 cases plus an exact SHA-256 manifest.
- `tools/generate_vectors.py`: standard-library deterministic generator.
- `tools/check_vectors.py`: standard-library schema/count/hash/mock-only, scenario-sentinel, and text-hygiene validator.
- `reports/`: frozen WP1 snapshot hashes, live delta, coverage map, validation evidence, and integration notes.

## Permitted lightweight validation

Run from the repository root:

```sh
python3 -I crates/mgo-conformance/tools/generate_vectors.py
python3 -I crates/mgo-conformance/tools/check_vectors.py
rustfmt --edition 2021 --check crates/mgo-conformance/src/*.rs crates/mgo-conformance/tests/conformance.rs
```

The checker includes a dedicated whitespace/conflict-marker scan because the entire crate is untracked during WP2 and `git diff --check` does not cover new files.

Do not run Cargo build/test/clippy in the WP2 phase; the global heavy slot is reserved for WP1 integration. The Rust suite and integration tests are provided for that later phase and are not build-verified here.

## Contract snapshots

`reports/wp1-used-contract-snapshot.sha256` is an exact copy of the frozen 174-file WP1 manifest, whose SHA-256 is `3a0a0871fdeaccb96c780c75a5f943b0575af9e543016abe61580977bd848482`. `reports/wp1-live-delta.md` records the transition from the preserved historical WP2 inputs to this frozen contract identity. The active vectors cover 25 typed-operation rows, 18 target-result semantic cases, 72 activation status/recovery/receipt combinations, and 21 second-remediation contract rows. Prior suite evidence remains under `reports/history/`; it is not rewritten as if it had always targeted the frozen contract.
