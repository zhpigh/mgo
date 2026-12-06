# Item 145: real `mgo-peer` transport and AEAD channel (2026-12-06)

## Provenance

- Repository: `https://github.com/zhpigh/mgo`
- Branch: `zhpigh/phase1-peer-real-transport`
- Integration base head: `c7bfc4bd1f6d4009489b55e1c3f5541b719f2138`
  (`zhpigh/phase1-integrated-all`)
- Tested code head (exact SHA): `004b9e653e768585383c9a1d95e10447c1c77ddb`
- Pull request: <https://github.com/zhpigh/mgo/pull/9> (draft)
- Task / dispatch: `task_c03cb92c732c` / `ctx_306f6a55ebcc`
- Worker Orca session: `f22c3d2b-03c5-45ed-9b9d-43abd1b81a79`
- Coordinator Orca session: `49652833-756d-40b6-818b-29e2d82ac751`
- Hosted evidence lane (push): run `47662799736`, conclusion `success`
  <https://github.com/zhpigh/mgo/actions/runs/47662799736>
- Hosted strict gate (push, `head-check`): run `47662799735`, conclusion
  `success`
  <https://github.com/zhpigh/mgo/actions/runs/47662799735>
- This evidence file is a documentation-only delta on top of `004b9e6`; the
  code and tests it describes are byte-identical to `004b9e6`.

## What was added

- `crates/mgo-peer/src/transport/socket.rs`: `SocketListener` and
  `SocketTransport`. The listener binds `127.0.0.1:0` only; there is no API
  that accepts a bind address. The connector refuses a non-loopback target
  before calling `TcpStream::connect`. Frames are `u32` big-endian length
  prefixed with a body of `pairing_id_len || pairing_id || generation ||
  ciphertext_len || ciphertext`. A clean EOF at a frame boundary is
  `Ok(None)`; a bad prefix, trailing byte, or truncated body is
  `FrameMalformed`, never a partial frame.
- `crates/mgo-peer/src/transport/aead.rs`: `ChaCha20Poly1305Crypto`, a real
  RFC 8439 provider. Each seal samples a fresh 96-bit nonce from the
  operating-system RNG and authenticates the key generation as associated
  data. Tampering returns `AuthenticationFailed`; a generation mismatch
  returns `KeyGenerationMismatch`.
- `production_channel`: the production `SecureChannel` constructor that
  injects the real provider. `MockCrypto` and `FakeTransport` remain the
  deterministic fixtures; no production constructor selects them.
- `TransportError::FrameMalformed`: the honest wire-framing error.
- The root `[workspace.dependencies]` table was not edited. The dependency is
  declared only in `crates/mgo-peer/Cargo.toml`.

## Dependency record

| Field | Value |
| --- | --- |
| Name | `chacha20poly1305` |
| Version | `0.10.1` |
| License | `Apache-2.0 OR MIT` |
| Kind | Normal, pure-Rust library dependency; no third-party source copied |
| Why | RFC 8439 ChaCha20-Poly1305; pure Rust; no C/platform dependency; independent NCC Group implementation review with no significant findings (<https://research.nccgroup.com/2020/02/26/public-report-rustcrypto-aes-gcm-and-chacha20poly1305-implementation-review/>) |

Transitive packages added to `Cargo.lock` by the resolver: `aead 0.5.2`,
`chacha20 0.9.1`, `cipher 0.4.4`, `getrandom 0.2.17`, `inout 0.1.4`,
`opaque-debug 0.3.1`, `poly1305 0.8.0`, `rand_core 0.6.4`, `subtle 2.6.1`,
`universal-hash 0.5.1`, `wasi 0.11.1+wasi-snapshot-preview1`, `zeroize 1.9.2`.

## Hosted lane results for `004b9e6`

Toolchain reported by the evidence job:

- `rustc 1.100.1 (20ddd0171 2026-11-25)`
- `cargo 1.100.1 (3acc79c0c 2026-11-05)`
- Runner: GitHub-hosted `ubuntu-latest` (not a physical device host)

Commands (exactly the repository gate):

```text
cargo fmt --all -- --check
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace --no-fail-fast -- --test-threads=2
cargo test --workspace --no-fail-fast -- --ignored --test-threads=2
python3 scripts/check_docs.py
python3 scripts/check_skill_package.py
python3 scripts/check_source_drop.py
bash scripts/check_privacy.sh
cargo build -p mgo-daemon -p mgo-cli -p mgo-mcp
```

| Stage | Outcome |
| --- | --- |
| fmt | success |
| clippy | success |
| test | success |
| ignored-tests | success |
| policy | success |
| build | success |
| integration | success |

### Test totals

Summing every per-target `test result: ok. N passed` line in the evidence
lane log:

- Summed passed: **495**
- `test result: FAILED` count: **0**
- The prior integration head floor was 482; the 13 new tests are the 10
  transport/AEAD tests plus 3 framing tests in `socket.rs`.

### Policy and integration scripts

| Check | Result |
| --- | --- |
| `check_docs.py` | PASS |
| `check_skill_package.py` | PASS |
| `check_source_drop.py` | PASS |
| `check_privacy.sh` | PASS |
| `harness.py` | PASS |
| `daemon_smoke.py` | PASS |
| `stdio_contract.py` | PASS |
| `mock_contract.py` | PASS |
| `cli_contract.py` | PASS |
| `mcp_contract.py` | PASS |
| `failure_injection.py` | PASS |
| `disk_preflight_test.py` | PASS |
| `resource_preflight_test.py` | PASS |
| `skill_package_contract.py` | PASS |
| `source_drop_contract.py` | PASS |

The strict `head-check` job also printed
`quality gate: all Phase 1 stages passed` for `004b9e6`. The `merge-candidate`
job is skipped on a `push` event by workflow design.

## What is now real, and how it was proved

Compile-proved and deterministically tested:

- A real TCP socket transport moves real `SealedFrame` bytes end to end on
  loopback, and the sealed plaintext round-trips exactly
  (`real_socket_transport_round_trips_sealed_frames`).
- The exact-pair `TrustedLan` path is accepted and round-trips on the same
  loopback-backed transport; an unlisted pair is refused
  (`trusted_lan_path_requires_the_exact_pair_and_round_trips`).
- Unapproved bindings are refused before any bind or connect attempt; the
  test observes process-wide attempt counters
  (`unapproved_bindings_are_refused_before_any_socket_is_opened`).
- The listener binds loopback and the connector refuses an off-loopback
  target without attempting a connection
  (`real_transport_never_uses_an_off_loopback_address`).
- Tampered AEAD ciphertext returns `AuthenticationFailed`; a wrong generation
  returns `KeyGenerationMismatch`; the same plaintext seals to different
  ciphertext because the nonce is fresh
  (`real_aead_rejects_tampering_and_generation_replay`,
  `real_aead_samples_a_fresh_nonce_per_seal`).
- A bad length prefix and a truncated frame are `FrameMalformed`; a clean EOF
  is `Ok(None)` (`real_socket_transport_rejects_a_bad_length_prefix`,
  `real_socket_transport_rejects_a_truncated_frame`,
  `real_socket_transport_returns_none_only_on_clean_eof`).

Observed running (hosted runner only): the commands and totals above.

## Limits / not verified

- No named physical device was used. This change makes no L2+ device claim.
- `Binding::SameHostUsb` is loopback-backed; no USB device or USB framing is
  implemented.
- `Binding::TrustedLan` is policy-authorized but loopback-backed. No listener
  reachable from another host exists in this phase, so off-host trusted-LAN
  reachability is **not** verified.
- No key agreement, rotation transport, or production key store was added.
  Pairing still supplies the 32-byte key material through the crate's fixture
  record. The AEAD is real; the key lifecycle is not production-complete.
- The existing Direction-D integration harness continues to use
  `FakeTransport` and `MockCrypto`, as required: the fixture must remain where
  deterministic integration expects it. Wiring a runtime bridge to
  `SocketTransport` is a separate change and remains mock-only at that layer.
- The real transport is tested on loopback only; no public-Internet, relay,
  cloud-broker, or arbitrary-tunnel path exists, by design.

## Supplementary local pre-push checks

Run on 2026-12-06 on the worker host after `scripts/check_resources.py`
reported the machine-wide heavy slot free (`ok: true`):

| Command | Outcome |
| --- | --- |
| `cargo fmt --all -- --check` | pass |
| `cargo clippy -p mgo-peer --all-targets -- -D warnings` | pass |
| `cargo test -p mgo-peer -- --test-threads=2` | 47 passed, 0 failed |
| `cargo test --workspace --no-fail-fast -- --test-threads=2` | 495 passed, 0 failed |
| `python3 scripts/check_docs.py` | pass |
| `python3 scripts/check_source_drop.py` | pass |
| `bash scripts/check_privacy.sh` | pass (453 file scans) |

Local toolchain: `rustc 1.98.0 (88d9e12ae 2026-08-18)`,
`cargo 1.98.0 (797e8a9bc 2026-08-05)`. The hosted lane above is the
authoritative result because the local toolchain differs.
