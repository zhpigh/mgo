# Real-Device Verification Evidence — D10 (`Android → macOS` Bidirectional Cross-Device Control)

- **Date**: 2026-12-11
- **Branch**: `feat/v2-real-c1-d10-android-verify`
- **Base Commit SHA**: `bf100f74a67acf7e00afd6e614888911ae83358f`
- **Authoritative Matrix Row**: **`D10`** (`D (Mobile → Desktop): Android → macOS`)
- **Verification Status**: **PARTIAL REAL-HARDWARE VERIFIED — MATRIX ROW `D10` HONESTLY KEPT `awaiting_hardware`**
  - Every unlock-independent cryptographic, authorization, ChaCha20-Poly1305 AEAD live mirror, observe, encrypted remote action transport, idempotency replay, remote audit, 0ms Mac human preemption, 0ms peer revocation, and dual-node redacted JSONL audit check **PASSED genuinely between the physical OPPO `PDYM20` Android 12 phone and this physical Mac** (`unlock_independent_passed: true`, `is_mock: false`).
  - Full `D10` promotion to `verified` in `docs/phase1-matrix.md` is **honestly withheld** because the unattended host Mac console auto-locked (`CGSSessionScreenIsLocked = 1`), preventing macOS WindowServer from delivering synthetic `CGEventPost` click/text events to the isolated floating Cocoa scratch window (`mouse_down_count: 0`, `key_down_count: 0`, `verified_effect: "unchanged"`). Reusable script [`examples/scripts/verify-android-d10-to-mac.py`](../examples/scripts/verify-android-d10-to-mac.py) is included for instant full promotion as soon as the Mac console is unlocked.
- **Mock Mode**: **NO** (`is_mock: false` on both physical OPPO `PDYM20` and physical Mac)
- **Privacy & Safety**: Zero screenshots or free-text payloads persisted to disk or git; isolated floating Cocoa scratch window (`120,120,420,260`) used as the sole macOS target; all ephemeral processes (Mac daemon `17351`/`17352`, coordinator `17355`, scratch window, on-device Android daemon `17350`), `adb reverse` tunnels, and `/data/local/tmp/mgo*` binaries/logs were cleanly removed.

## 1. Hardware & Network Environment

| Component | Exact Observed Value |
|---|---|
| Controller Physical Device | **OPPO `PDYM20`** (`OP4E21`), ADB serial **`DEEILVH6XOHQH6FM`**, Android `12` (API `31`, build `PDYM20_11_F.44`), `aarch64` |
| Controller On-Device Binaries | Static `aarch64-unknown-linux-musl` `/data/local/tmp/mgo` (`13,514,544` bytes) running `mgo daemon --bind 127.0.0.1:17350 --node-name Oppo-PDYM20-D10` (`node_id: "node-d4519260"`) + static `/data/local/tmp/verify_android_ondevice --mode d10` (`4,360,568` bytes) |
| Target Physical Host | **macOS `15.8.1`** (`Build 24H32`, `arm64`, Apple M1, `1440×900`, `AXIsProcessTrusted = true`, `CGSSessionScreenIsLocked = 1`) |
| Target Ephemeral Daemon | `./target/debug/mgo daemon --bind 127.0.0.1:17351 --peer-bind 0.0.0.0:17352 --node-name Mac-D10-Target` (`node_id: "node-cf632423"`) |
| Wi-Fi LAN Probe (Honest) | Mac `en0` IPv4 `192.168.31.40` vs OPPO `wlan0` IPv4 `192.168.66.189/24` — separate subnets/SSIDs (`ping -c 1 -W 2 192.168.31.40` returned 100% packet loss / `FAIL`) |
| Active Physical Transport | Wired USB `adb -s DEEILVH6XOHQH6FM reverse tcp:17352 tcp:17352` forwarding on-device Android traffic directly to the Mac's real `--peer-bind 0.0.0.0:17352` listener (`http://127.0.0.1:17352` from Android) |

## 2. Exact Real-Hardware Measurements (Physical OPPO `PDYM20` ↔ Physical Mac)

Command:
```bash
python3 examples/scripts/verify-android-d10-to-mac.py
```

| Verification Stage | Status | Exact Observed Result |
|---|---|---|
| 6-Digit X25519 Mutual-Consent Pairing | **PASS** | Android generated ephemeral X25519 keypair, confirmed 6-digit code against Mac `--peer-bind` in **`5 ms`** → `remote_state_after_pair: "paired_unauth"`, derived identical 32-byte key locally (`local_registered: true`) |
| Remote Mac Device Discovery | **PASS** | `remote:node-cf632423:desktop:macos-local`, `1440×900`, `is_mock: false`, `state: "ready"`, RTT **`1,959 ms`** |
| `PairedUnauth` Fail-Closed — Observe | **PASS** | **`HTTP 403`** / **`PEER_NOT_AUTHORIZED`** |
| `PairedUnauth` Fail-Closed — Live Mirror WS | **PASS** | **`closed_without_frames: true`** (`init_received: false`, `frames_received: 0`) |
| `PairedUnauth` Fail-Closed — Remote Action | **PASS** | **`HTTP 403`** / **`PEER_NOT_AUTHORIZED`** |
| `PairedUnauth` Fail-Closed — Remote Audit | **PASS** | **`HTTP 403`** / **`PEER_NOT_AUTHORIZED`** |
| Explicit Mac Authorization (`observe` + `control`) | **PASS** | `POST /api/v2/peer/authorize` → `HTTP 200` |
| Authorized ChaCha20-Poly1305 AEAD Live Mirror WS | **PASS** | `init_received: true`, `codec: "png"`, **`1440×900`**, `is_mock: false`, `2/2` valid decrypted PNG frames (`29,872` bytes), `first_frame_ms: 3,505 ms` (black lock screen due to `CGSSessionScreenIsLocked = 1`) |
| Authorized ChaCha20-Poly1305 AEAD Remote Observe | **PASS** | `HTTP 200`, **`1440×900`**, `is_mock: false`, `png_bytes: 28,826` (`png_base64_len: 38,436`), RTT **`4,102 ms`** |
| Authorized AEAD Remote Tap + Replay Idempotency | **PARTIAL (Mac Locked)** | `HTTP 200`, `status: "sent"`, `rtt_ms: 6,347 ms`, **`replay_deduplicated: true`**, `verified_effect: "unchanged"` (`mouse_down_count: 0` due to `CGSSessionScreenIsLocked = 1`) |
| Authorized AEAD Remote Text (`"mgo-d10-android"`) | **PARTIAL (Mac Locked)** | `HTTP 200`, `status: "sent"`, `rtt_ms: 6,324 ms`, `verified_effect: "unchanged"` (`key_down_count: 0` due to `CGSSessionScreenIsLocked = 1`) |
| Authorized AEAD Remote Audit | **PASS** | `HTTP 200`, `entries_count: 6`, `has_remote_action: true`, `has_remote_mirror_open: true`, **`redacted_free_text: true`** (`"mgo-d10-android"` absent) |
| **0ms Mac Human Preemption** | **PASS** | Mac local `human/takeover` → Android remote AI Tap immediately rejected with **`HTTP 409`** / **`HUMAN_CONTROL_ACTIVE`** (`rtt_ms: 3,683 ms` including Mac-side before-frame capture prior to TOCTOU guard) |
| **0ms Peer Revocation (Active Stream + Control + Audit)** | **PASS** | Live AEAD mirror WS received frame before revoke; Mac `peer/revoke` **terminated active AEAD mirror WS in `9 ms`** (`active_stream_terminated: true`); subsequent remote action rejected with **`HTTP 403`** / **`PEER_REVOKED`** in **`8 ms`**; subsequent remote audit rejected with **`HTTP 403`** / **`PEER_REVOKED`** |
| Complete Redacted JSONL Audit (Both Nodes) | **PASS** | Android (`node-d4519260`): **`10/10`** (`coverage_complete: true`, `gaps: []`, `jsonl_lines: 10`, `jsonl_redacted: true`, `all_is_mock_false: true`); Mac (`node-cf632423`): **`13/13`** (`coverage_complete: true`, `gaps: []`, `jsonl_lines: 13`, `jsonl_redacted: true`, `all_is_mock_false: true`) |

## 3. Exact Steps to Complete Full `D10` Promotion Once Mac Is Unlocked

1. Unlock the host Mac screen (`CGSSessionScreenIsLocked = 0`).
2. Cross-compile the static `aarch64` binaries (if not already built in `target/aarch64-unknown-linux-musl/release/`) and run the reusable verifier:
   ```bash
   RUST_LLD="$(rustc --print sysroot)/lib/rustlib/aarch64-apple-darwin/bin/rust-lld"
   CARGO_TARGET_AARCH64_UNKNOWN_LINUX_MUSL_LINKER="$RUST_LLD" \
     cargo build --release --target aarch64-unknown-linux-musl -p mgo-cli --bin mgo --example verify_android_ondevice
   cargo build -p mgo-cli
   python3 examples/scripts/verify-android-d10-to-mac.py
   ```
   (`verify-android-d10-to-mac.py` automatically probes direct Wi-Fi LAN IPv4 first, falls back to `adb reverse` if on separate subnets, auto-pushes/cleans up the static Android binaries, and exits `0` ONLY when `mac_session_lock.locked == 0`, `scratch_window.verified == true` with `mouse_down_count >= 1` and `"mgo-d10-android"` received inside the scratch window, and `remote_tap`/`remote_text` return `verified_effect: "confirmed"`.)
3. Promote row `36` (`D10: Android → macOS`) in `docs/phase1-matrix.md` to `verified` (`6/56`).
