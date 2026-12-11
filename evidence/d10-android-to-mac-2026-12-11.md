# Real-Device Verification Evidence — D10 (`Android → macOS` Bidirectional Cross-Device Control)

- **Date**: 2026-12-11
- **Run Window (UTC)**: `2026-12-11T04:35:39Z` → `2026-12-11T04:36:24Z` (`44s`, exit code `0`)
- **Branch**: `feat/v2-real-d10-android-to-mac`
- **Base Commit SHA**: `05731a9cccac79ee678ad60472916097ba9d2cbd`
- **Authoritative Matrix Row**: **`D10`** (`D (Mobile → Desktop): Android → macOS`)
- **Verification Status**: **FULL REAL-HARDWARE VERIFIED — PROMOTED TO `verified` (`6/56`; Local `3/7`, Cross-Device `3/49`, P0 `2/4`, all 4 directions A/B/C/D real-hardware verified)**
  - Every end-to-end assertion passed genuinely on the unlocked host Mac (`CGSSessionScreenIsLocked = 0`) and physical OPPO `PDYM20` Android 12 phone (`passed: true`, `unlock_independent_passed: true`, `is_mock: false`, `ondevice_exit_code: 0`):
    - 6-digit X25519 mutual-consent pairing (`PairedUnauth`) + 4-channel fail-closed (`403 PEER_NOT_AUTHORIZED` / closed mirror WS without frames)
    - Mandatory ChaCha20-Poly1305 AEAD encrypted live macOS screen mirror (`1440×900`, bright non-black desktop frames `non_black_ratio: 0.997`, `mean_lum: 174.8`) and remote observe
    - Android-initiated remote Tap (with `operation_id` replay deduplication) and remote Text (`"mgo-d10-android"`) delivered to the isolated floating Cocoa scratch window with **genuine native Cocoa receipts** (`mouse_down_count: 1` at exact center `[330, 250]`, `key_down_count: 15`, `received_text: "mgo-d10-android"`, `verified: true`) AND **`EffectVerdict::Confirmed`** on both actions
    - Real 0ms Mac human preemption (`HTTP 409 / HUMAN_CONTROL_ACTIVE`)
    - Real 0ms Mac peer revocation (active AEAD mirror WS terminated in `6 ms`; post-revoke action & remote audit rejected with `HTTP 403 / PEER_REVOKED`)
    - Complete redacted JSONL audit on both physical nodes (`10/10` Android, `13/13` Mac, `gaps: []`, `all_is_mock_false: true`)
- **Mock Mode**: **NO** (`is_mock: false` on both physical OPPO `PDYM20` and physical Mac)
- **Privacy & Safety**: Zero screenshots or free-text payloads persisted to disk or git; isolated floating Cocoa scratch window (`120,120,420,260`) used as the sole macOS target without disturbing any unrelated user window; all ephemeral processes (Mac daemon `17351`/`17352`, coordinator `17355`, scratch window, bounded `caffeinate -u -t 300`, on-device Android daemon `17350`), `adb reverse` tunnels, and pushed `/data/local/tmp/mgo`, `/data/local/tmp/verify_android_ondevice`, and `/data/local/tmp/mgo-d10-*` files were cleanly removed and verified absent.

## 1. Hardware, Toolchain & Network Environment

| Component | Exact Observed Value |
|---|---|
| Controller Physical Device | **OPPO `PDYM20`** (`OP4E21`), ADB serial **`DEEILVH6XOHQH6FM`**, Android `12` (API `31`, build `PDYM20_11_F.44`), `aarch64` |
| Rust & ADB Toolchain | `rustc 1.98.0 (88d9e12ae 2026-08-18)`, `cargo 1.98.0 (797e8a9bc 2026-08-05)`, bundled `rust-lld`, `adb 1.0.41 (37.0.1-15733141)` |
| Controller On-Device Binaries | Static `aarch64-unknown-linux-musl` `/data/local/tmp/mgo` (`13,514,432` bytes) running `mgo daemon --bind 127.0.0.1:17350 --node-name Oppo-PDYM20-D10` (`node_id: "node-7e38f87d"`) + static `/data/local/tmp/verify_android_ondevice --mode d10` (`4,381,360` bytes) |
| Target Physical Host | **macOS `15.8.1`** (`Build 24H32`, `arm64`, Apple M1, `1440×900`, `AXIsProcessTrusted = true`, **`CGSSessionScreenIsLocked = 0`** unlocked) |
| Target Ephemeral Daemon | `./target/debug/mgo` (`41,583,256` bytes) running `daemon --bind 127.0.0.1:17351 --peer-bind 0.0.0.0:17352 --node-name Mac-D10-Target` (`node_id: "node-39588e03"`) |
| Wi-Fi LAN Probe (Honest) | Mac `en0` IPv4 `192.168.31.40` vs OPPO `wlan0` IPv4 `192.168.66.189/24` — separate subnets/SSIDs (`ping -c 1 -W 2 192.168.31.40` returned `FAIL`) |
| Active Physical Transport | Wired USB `adb -s DEEILVH6XOHQH6FM reverse tcp:17352 tcp:17352` (and `tcp:17355` for authenticated phase coordinator) forwarding on-device Android traffic directly to the Mac's real `--peer-bind 0.0.0.0:17352` listener (`http://127.0.0.1:17352` from Android) |

## 2. Reproducible Commands

```bash
RUST_LLD="$(rustc --print sysroot)/lib/rustlib/aarch64-apple-darwin/bin/rust-lld"
cargo build -p mgo-cli --bin mgo
CARGO_TARGET_AARCH64_UNKNOWN_LINUX_MUSL_LINKER="$RUST_LLD" \
  cargo build --release --target aarch64-unknown-linux-musl -p mgo-cli --bin mgo --example verify_android_ondevice
python3 examples/scripts/verify-android-d10-to-mac.py
```

## 3. Exact Real-Hardware Measurements (Physical OPPO `PDYM20` ↔ Unlocked Physical Mac)

| Verification Stage | Status | Exact Observed Result |
|---|---|---|
| 6-Digit X25519 Mutual-Consent Pairing | **PASS** | Android generated ephemeral X25519 keypair, confirmed 6-digit code against Mac `--peer-bind` in **`5 ms`** → `remote_state_after_pair: "paired_unauth"`, derived identical 32-byte key locally (`local_registered: true`) |
| Remote Mac Device Discovery | **PASS** | `remote:node-39588e03:desktop:macos-local`, `1440×900`, `is_mock: false`, `state: "ready"`, `detail: "TCC Accessibility trusted"`, RTT **`2,498 ms`** |
| `PairedUnauth` Fail-Closed — Observe | **PASS** | **`HTTP 403`** / **`PEER_NOT_AUTHORIZED`** |
| `PairedUnauth` Fail-Closed — Live Mirror WS | **PASS** | **`closed_without_frames: true`** (`init_received: false`, `frames_received: 0`) |
| `PairedUnauth` Fail-Closed — Remote Action | **PASS** | **`HTTP 403`** / **`PEER_NOT_AUTHORIZED`** |
| `PairedUnauth` Fail-Closed — Remote Audit | **PASS** | **`HTTP 403`** / **`PEER_NOT_AUTHORIZED`** |
| Explicit Mac Authorization (`observe` + `control`) | **PASS** | `POST /api/v2/peer/authorize` → `HTTP 200` (`ts_ms: 1796963751770`) |
| Authorized ChaCha20-Poly1305 AEAD Live Mirror WS | **PASS** | `init_received: true`, `codec: "png"`, **`1440×900`**, `is_mock: false`, `2/2` valid decrypted PNG frames (`last_png_bytes: 312,898`), `first_frame_ms: 3,886 ms`, **`mean_lum: 174.8`**, **`non_black_ratio: 0.997`** (non-black unlocked macOS desktop) |
| Authorized ChaCha20-Poly1305 AEAD Remote Observe | **PASS** | `HTTP 200`, **`1440×900`**, `is_mock: false`, `png_bytes: 489,669` (`png_base64_len: 652,892`), **`mean_lum: 174.8`**, **`non_black_ratio: 0.997`**, RTT **`4,573 ms`** |
| Authorized AEAD Remote Tap + Replay Idempotency | **PASS** | `HTTP 200`, `status: "sent"`, **`verified_effect: "confirmed"`** (`changed_pixels: 64,983`, `cluster_pixels: 36,309`, `cluster_bbox: [190, 185, 470, 315]`), RTT **`7,102 ms`**, **`replay_deduplicated: true`** (`replay_http: 200`) |
| Authorized AEAD Remote Text (`"mgo-d10-android"`) | **PASS** | `HTTP 200`, `status: "sent"`, **`verified_effect: "confirmed"`** (`changed_pixels: 37,249`, `cluster_pixels: 36,576`, `cluster_bbox: [190, 185, 470, 315]`), RTT **`7,355 ms`** |
| Isolated Cocoa Scratch Window Native Receipts | **PASS** | `cg_rect: [120, 120, 420, 260]`, `center: [330, 250]`, **`mouse_down_count: 1`** at **`[[330, 250]]`**, **`key_down_count: 15`**, **`received_text: "mgo-d10-android"`**, **`verified: true`** |
| Authorized AEAD Remote Audit | **PASS** | `HTTP 200`, `entries_count: 6`, `has_remote_action: true`, `has_remote_mirror_open: true`, **`redacted_free_text: true`** (`"mgo-d10-android"` absent) |
| **0ms Mac Human Preemption** | **PASS** | Mac local `human/takeover` (`HTTP 200`, `ts_ms: 1796963777097`) → Android remote AI Tap immediately rejected with **`HTTP 409`** / **`HUMAN_CONTROL_ACTIVE`** (`rtt_ms: 3,824 ms` including Mac-side before-frame capture prior to TOCTOU guard) |
| **0ms Peer Revocation (Active Stream + Control + Audit)** | **PASS** | Live AEAD mirror WS received frame before revoke; Mac `human/release` + `peer/revoke` (`HTTP 200`, `ts_ms: 1796963782911`) **terminated active AEAD mirror WS in `6 ms`** (`active_stream_terminated: true`); subsequent remote action rejected with **`HTTP 403`** / **`PEER_REVOKED`** in **`4 ms`**; subsequent remote audit rejected with **`HTTP 403`** / **`PEER_REVOKED`** |
| Complete Redacted JSONL Audit (Both Nodes) | **PASS** | Android (`node-7e38f87d`): **`10/10`** (`coverage_complete: true`, `gaps: []`, `jsonl_lines: 10`, `jsonl_redacted: true`, `all_is_mock_false: true`); Mac (`node-39588e03`): **`13/13`** (`coverage_complete: true`, `gaps: []`, `jsonl_lines: 13`, `jsonl_redacted: true`, `all_is_mock_false: true`) |

## 4. Cleanup & Limitations

- **Cleanup Verified**:
  - OPPO `PDYM20` (`DEEILVH6XOHQH6FM`): zero running `mgo` / `verify_android_ondevice` processes, zero `/data/local/tmp/mgo`, `/data/local/tmp/verify_android_ondevice`, or `/data/local/tmp/mgo-d10-*` files, zero `adb reverse` tunnels remaining.
  - Host Mac: zero leftover `mgo daemon`, `mgo-scratch-window`, or bounded `caffeinate -u -t 300` processes, and zero temporary screenshots left on disk or in git.
- **Transport Note**: Direct Wi-Fi LAN IPv4 between `192.168.31.40` (Mac `en0`) and `192.168.66.189/24` (OPPO `wlan0`) is isolated across separate SSIDs/subnets (`ping` failed), so the run used wired USB `adb reverse` over TCP to reach the Mac's real `--peer-bind 0.0.0.0:17352` endpoint while exercising the full X25519 + ChaCha20-Poly1305 AEAD peer wire stack. Same-subnet Wi-Fi LAN transport remains untested on this pair until both devices join the same SSID.
- **Local Quality Gates**: `python3 scripts/check-licenses.py` (`397` locked crates, `0` GPL/AGPL), `python3 -m py_compile examples/scripts/verify-android-d10-to-mac.py`, and `just check` (`cargo fmt --all -- --check`, `cargo clippy --workspace --all-targets -- -D warnings`, `cargo test --workspace`, `mgo verify --mock --json`, `mgo-desktop --smoke-mock`) all exited `0`.
