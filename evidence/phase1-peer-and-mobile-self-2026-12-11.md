# Evidence: Cross-Device LAN Auto-Discovery, Encrypted Peer Mesh (D / 36 Pairs), Direction C Mobile Self-Control Runtime & `mgo-desktop` Edge-Case Polish

- **Date**: 2026-12-11
- **Branch**: `feat/v2-peer-discovery-and-mobile-self` (branched from `master` at `a5e4838ac7672d5765724c91badd63c1a9468139`)
- **Host Environment**:
  - OS: `macOS 15.8.1` (`Build 24H32`), `arm64`
  - Toolchain: `rustc 1.98.0 (88d9e12ae 2026-08-18)`, `cargo 1.98.0 (797e8a9bc 2026-08-05)`

## 1. Honest Phase 1 42-Link Matrix Readiness Summary

> **Code Implementation & Deterministic Verification**: **`42/42` code-implemented & deterministically verified** (6 local + 36 cross-device across all 6 OSes: macOS, Windows, Linux, Android, iOS, HarmonyOS).
>
> **Real-Hardware Verification (strictly honest)**: **`2/42` hardware-verified** (`A1` macOS local + `B2` macOS → iPhone 12 Pro; P0: `1/4`, Local: `1/6`, Cross-Device: `1/36`). No other link is claimed hardware-verified without named-device evidence. `docs/phase1-matrix.md` was intentionally left untouched on this branch to avoid overlapping the parallel item 342 worker and will be consolidated on merge.

| Direction | Links | Code & Deterministic Status | Hardware-Verified | Key Implementation Surface |
| --- | --- | --- | --- | --- |
| **A (Desktop → Self)** | A1–A3 (3) | 3/3 implemented | **1/3** (A1) | `MacosDesktopBackend`, `WindowsDesktopBackend`, `LinuxDesktopBackend` |
| **C (Phone → Self)** | C1–C3 (3) | **3/3 implemented & loopback-verified** | **0/3** | `AndroidSelfBackend`, `IosSelfBackend`, `HarmonySelfBackend`, `MobileSelfBackend`, `mobile/` MIT bridges |
| **B (Desktop → Attached Phone)** | B1–B9 (9) | 9/9 implemented | **1/9** (B2) | `AndroidBackend`, `IosBackend`, `HarmonyOsBackend` (+ `RemotePeerBackend` fallback for non-macOS iOS) |
| **D (Cross-Device Mesh)** | D1–D27 (27) + all 36 pairs | **27/27 (36/36 mesh) implemented & dual-daemon E2E verified** | **0/27** | `PeerRegistry` (Ed25519 beacons + X25519 6-digit pairing + `pairing != authorization`), `RemotePeerBackend` (AEAD encrypted live mirror WS + AEAD actions + audit + 0ms preemption/revocation) |
| **Total** | **42** | **42/42 code-implemented & deterministically verified** | **2/42** (A1 + B2) | Unified `MgoNode` + `ControlBackend` + 12 MCP tools + CLI `--json` + `mgo-desktop` |

## 2. License Audit (Strict MIT / Apache-2.0 / BSD Only)

Verified via `cargo metadata --format-version 1`:
- **Total workspace + transitive crates**: `396`
- **GPL / AGPL / MPL-only crates**: **`0`**
- Newly added crates:
  - `ed25519-dalek 2.2.0` (`BSD-3-Clause`)
  - `x25519-dalek 2.0.1` (`BSD-3-Clause`)
  - `curve25519-dalek 4.1.3` (`BSD-3-Clause`)
  - `curve25519-dalek-derive 0.1.1` (`MIT/Apache-2.0`)
  - `ed25519 2.2.3` (`Apache-2.0 OR MIT`)
  - `signature 2.2.0` (`Apache-2.0 OR MIT`)
  - `fiat-crypto 0.2.9` (`MIT OR Apache-2.0 OR BSD-1-Clause`)
  - `socket2 0.6.5` (`MIT OR Apache-2.0`)

## 3. Deliverables Verified

### Deliverable 1 — LAN Auto-Discovery & Mutual-Consent Encrypted Peer Mesh
- **LAN Auto-Discovery (`crates/mgo-core/src/peer.rs`, `crates/mgo-daemon/src/lib.rs`, `crates/mgo-cli/src/main.rs`)**:
  - Ed25519-signed `NodeBeacon { node_id, display_name, platform, peer_addr, protocol_version, ts_ms, identity_pubkey_hex, signature_hex }` broadcast over UDP multicast `239.255.173.20:17321` (opt-in default on when `--peer-bind` is set; disabled in unit tests unless configured; deterministic loopback UDP mode for CI).
  - Exposed `GET /api/v2/peer/discovered` and `mgo peer discover --json` (retaining `mgo pair` alias for backward compatibility).
- **6-Digit Mutual-Consent Pairing (120s TTL) + X25519/Ed25519 Key Agreement (`pairing != authorization`)**:
  - `POST /api/v2/peer/pair/init` issues a 120s-TTL 6-digit code + Ed25519-signed ephemeral X25519 public key.
  - `POST /api/v2/peer/pair/confirm` validates the 6-digit code in constant time, derives the 32-byte symmetric key via X25519 Diffie-Hellman bound to `(pairing_id, code)`, and enters `PairedUnauth` (ZERO control and ZERO live mirror streaming).
  - `POST /api/v2/peer/authorize` explicitly grants `observe` / `control` scopes (`Authorized`).
- **AEAD Encrypted Remote Control, Live Mirror Streaming Proxy & 0ms Revocation (`crates/mgo-backends/src/remote_peer.rs`, `crates/mgo-daemon/src/lib.rs`)**:
  - `/ws/v2/peer/remote/mirror/{device_id}` + `RemotePeerBackend::start_stream` relay live video frames encrypted with ChaCha20-Poly1305 AEAD (`seal_peer_envelope` / `open_peer_envelope`), with HMAC-SHA256 upgrade authentication and nonce replay protection.
  - `RemotePeerBackend::execute_action` encrypts action payloads with ChaCha20-Poly1305 AEAD (`X-Mgo-Encrypted: chacha20poly1305`) and forwards remote audit queries via `GET /api/v2/peer/remote/audit`.
  - Remote local human takeover blocks remote AI in 0ms (`HUMAN_CONTROL_ACTIVE`); `POST /api/v2/peer/revoke` broadcasts immediately to terminate BOTH active live mirror streams AND subsequent remote control (`PEER_REVOKED`).
- **Dual-Daemon E2E Integration Test**: `crates/mgo-daemon/tests/peer_mesh_e2e.rs::dual_daemon_lan_discovery_x25519_pairing_encrypted_stream_preemption_and_revocation` — **PASS** (`0.25s`).

### Deliverable 2 — Direction C Mobile On-Device Self-Control Runtime
- Upgraded `crates/mgo-backends/src/mobile_self.rs` into structured loopback-only on-device backends sharing `ControlBackend`, `SessionManager`, 0ms human preemption, 3-state idempotency, high-risk approval gate, and redacted JSONL audit:
  - `AndroidSelfBackend` (`mobile-self:android`): JSON-line loopback / `@mgo_android_self` bridge contract + MIT Kotlin service [`mobile/android/MgoSelfBridgeService.kt`](../mobile/android/MgoSelfBridgeService.kt).
  - `IosSelfBackend` (`mobile-self:ios`): localhost HTTP wire contract matching B2's MIT `MgoRunnerServer` XCUITest runner + honest Developer Mode / non-App-Store fail-closed documentation [`mobile/ios/README.md`](../mobile/ios/README.md).
  - `HarmonySelfBackend` (`mobile-self:harmonyos`): loopback JSON-line IPC bridge + MIT ArkTS service [`mobile/harmonyos/MgoSelfBridgeExtension.ets`](../mobile/harmonyos/MgoSelfBridgeExtension.ets), strictly fail-closed when absent.
- Verified end-to-end exposure through `mgo-daemon` and **all 12 MCP tools** (`crates/mgo-cli/src/mcp.rs::direction_c_mobile_self_exposed_via_daemon_and_mcp_with_preemption_and_audit` — **PASS**).

### Deliverable 3 — `mgo-desktop` Edge-Case Polish
- `crates/mgo-desktop/src/app.rs`: skips `RedrawRequested` (and zero-size `Resized` / `SurfaceError` re-requests) when `inner_size` is `0x0` (`app::tests::skips_redraw_when_minimized_zero_size` — **PASS**).
- `crates/mgo-desktop/src/client.rs`: calls `handle.join.abort()` on timed-out worker handles instead of dropping detached tasks, and wraps both `open_session` and `tokio_tungstenite::connect_async` with `tokio::select!` + `wait_for_cancel(&mut cancel_rx)` so shutdown completes `DELETE /api/v2/sessions/{id}` cleanly within budget (`client::tests::shutdown_cancels_stalled_connect_within_budget_and_deletes_sessions` — **PASS**).

## 4. Exact Quality Gate Commands & Outcomes

All commands exited `0`:

1. `cargo fmt --all -- --check` — **PASS**
2. `cargo clippy --workspace --all-targets -- -D warnings` — **PASS** (`0` warnings)
3. `cargo test --workspace` — **PASS** (**`65 passed; 0 failed`**):
   - `mgo-backends`: `26 passed` (includes 5 `mobile_self` tests including URL userinfo injection rejection, and 3 `remote_peer` AEAD downgrade/plaintext rejection tests)
   - `mgo-cli`: `7 passed` (includes `direction_c_mobile_self_exposed_via_daemon_and_mcp_with_preemption_and_audit`)
   - `mgo-core`: `18 passed` (includes `x25519_mutual_key_agreement_derives_identical_shared_secret`, `signed_lan_beacon_verifies_and_rejects_tampering`, and strict `PeerAccessScope` observe/control scope enforcement)
   - `mgo-daemon`: `3 passed` unit (including `wildcard_peer_bind_advertises_non_loopback_lan_ip_never_127_0_0_1`) + `2 passed` integration (`peer_mesh_e2e`: dual-daemon E2E + plaintext/transitive `remote:*` rejection regression)
   - `mgo-desktop`: `9 passed` (includes `skips_redraw_when_minimized_zero_size`, `shutdown_cancels_stalled_connect_within_budget_and_deletes_sessions`)
4. `cargo run -p mgo-cli -- verify --mock --json` — **PASS** (`passed: true`, `is_mock: true`, 8/8 checks passed, `ws_active_p95_ms: 2`, `audit_coverage_complete: true`, `duration_ms: 1533`)
5. `cargo run -p mgo-desktop -- --smoke-mock` — **PASS** (`passed: true`, `is_mock: true`, `devices_rendered: 2`, `frames_decoded: 8`, `decode_latency_p95_ms: 15`, `preemption_verified: true`, `isolation_verified: true`, `sessions_cleaned_up: 2`, `duration_ms: 758`)
6. `just check` — **PASS**

### Security & Protocol Hardening Regressions Verified (PR #37 Review Fixes)
- Unconditional ChaCha20-Poly1305 AEAD enforcement on remote peer WS mirror (`encrypted: false` init and plaintext binary frames rejected fail-closed; zero MITM downgrade).
- Eliminated fail-open plaintext fallback on AEAD seal and daemon peer handlers (`peer_remote_action`, `peer_remote_observe`, `peer_remote_audit`, and `ws_peer_remote_mirror` all require and emit AEAD-encrypted payloads fail-closed).
- Proper `reqwest::Url::parse` loopback validation in `mobile_self.rs` rejecting userinfo injection (`http://127.0.0.1:8187@evil`, `http://user@localhost:8187`) and non-loopback hosts.
- Transitive cross-peer proxy bypass blocked fail-closed (`403 PEER_NOT_AUTHORIZED`) on `remote:*` / `TargetKind::PairedRemote` targets across observe, action, and live mirror WS routes.
- Strict `pairing != authorization` enforcement via `PeerAccessScope`: `PairedUnauth` has empty scopes and is rejected (`403 PEER_NOT_AUTHORIZED`) on observe, UI tree, live mirror stream, audit, and control until explicitly authorized with matching scopes.
- Non-loopback LAN IPv4 auto-detection for `--peer-bind 0.0.0.0:<port>` beacons (`resolve_advertised_peer_url` + zero-packet UDP route lookup `detect_lan_ipv4`), never advertising unreachable `127.0.0.1`.

## 5. Honest Limitations & Scope Boundaries

- All peer mesh and Direction C integration tests ran deterministically over local loopback TCP/UDP sockets with synthetic frames (`is_mock: true` for dual-daemon mock devices; synthetic PNG test harnesses for Direction C loopback bridges).
- No physical Android, iPhone, HarmonyOS, Windows, or Linux device was tested in this PR; real-hardware verification remains strictly `2/42` (`A1` + `B2`).
- iOS on-device self-control (`C2`) remains strictly bounded by Apple's App Sandbox and requires a Developer Mode localhost XCUITest runner (`MgoRunnerServer`), failing closed whenever absent.
