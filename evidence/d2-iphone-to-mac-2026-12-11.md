# Real-Device Verification Evidence — D13 / Direction D (`iPhone → Mac` Bidirectional Cross-Device Control)

- **Date**: 2026-12-11
- **Branch**: `feat/v2-real-c2-d2-verify`
- **Base Commit SHA**: `a63dd05a9edb257378a57fe860242a6bb063b0f3`
- **Authoritative Matrix Row**: **`D13`** (`D (Mobile → Desktop): iOS → macOS`, referred to in the verification task as Direction D `iPhone → Mac` / D2; note `D2` in the 56-link table is `macOS → Linux`, which remains untouched as `awaiting_hardware`)
- **Verification Status**: **PARTIAL REAL-HARDWARE VERIFIED — MATRIX ROW `D13` HONESTLY KEPT `awaiting_hardware`**
  - Every cryptographic, authorization, AEAD live mirror, observe, remote action transport, 0ms Mac human preemption, 0ms peer revocation, and redacted JSONL audit check **PASSED genuinely on the physical iPhone 12 Pro ↔ physical Mac** (`is_mock: false`).
  - Full `D13` promotion to `verified` in `docs/phase1-matrix.md` is **honestly withheld** because the unattended host Mac console was locked (`CGSSessionScreenIsLocked = 1`), preventing macOS WindowServer from delivering synthetic `CGEventPost` click/text events to the isolated floating Cocoa scratch window (`mouse_down_count: 0`, `verified_effect: "unchanged"`). Additionally, Wi-Fi LAN (`192.168.124.7` → `192.168.124.243`) is gated by iOS 18 Local Network Privacy (`errno 65 / EHOSTUNREACH`) awaiting a one-time user tap on "Allow".
- **Mock Mode**: **NO** (`is_mock: false` on both physical iPhone 12 Pro and physical Mac)
- **Privacy & Safety**: Zero personal screenshots or free-text payloads persisted; isolated floating Cocoa scratch window (`120,120,420,260`) used as the sole macOS target; owner's live `mgo daemon :17320`, `mgo-desktop`, and `MgoRunnerUITests :8187` completely untouched; all ephemeral processes (`17341`, `17342`, `17345`, scratch window) terminated cleanly.

## 1. Hardware & Network Environment

| Component | Exact Observed Value |
|---|---|
| Controller Physical Device | **iPhone 12 Pro (`iPhone13,3`)**, `詹平的iPhone`, iOS `18.7.8`, UDID `00008101-000D0D9622B9003A`, CoreDevice `0BC313A8-6B18-5A5F-AFD6-2E0EC9B83797` |
| Controller Binary | Signed `MgoApp.app` (`8.5 MB` `arm64`, statically linked `libmgo_mobile_ffi.a`) launched via `xcrun devicectl device process launch --console` with `MGO_IOS_VERIFY_MODE=d2` |
| Target Physical Host | **macOS `15.8.1`** (`Build 24H32`, `arm64`, `1440×900`, `AXIsProcessTrusted = true`, `CGSSessionScreenIsLocked = 1`) |
| Target Ephemeral Daemon | `./target/debug/mgo daemon --bind 127.0.0.1:17341 --peer-bind [fdbb:6b2f:fe4d::2]:17342 --node-name Mac-D2-Target` |
| Transport Tested 1 (Wi-Fi LAN) | iPhone `en0` `192.168.124.7` → Mac `en0` `192.168.124.243:17342` (macOS Firewall disabled) |
| Transport Tested 2 (Wired USB CoreDevice IPv6 Tunnel) | iPhone `utun7` `fdbb:6b2f:fe4d::1` → Mac `utun9` `[fdbb:6b2f:fe4d::2]:17342` |

### Real-Hardware Bugs Discovered & Fixed During Verification
1. **5s HTTP Timeout Too Short for Real Cross-Device Visual Verification**: Real macOS `screencapture` round-trips over AEAD took `~3.5s` for `observe` and `~5.8s` for remote `ai_action` (before/after pixel verification on controller + target), hitting the hardcoded `5s` `reqwest::Client` timeout (`5003 ms`) in `crates/mgo-mobile-ffi/src/lib.rs` and `crates/mgo-backends/src/remote_peer.rs`. Raised request timeout to `20s` (with `5s` connect timeout), after which remote `tap` (`5,827 ms`) and `text` (`5,789 ms`) completed cleanly without timing out.
2. **Local Remote-Audit Proxy Route**: Added local-loopback-only `GET /api/v2/peer/peers/{peer_id}/audit` in `crates/mgo-daemon/src/lib.rs` (never exposed on `--peer-bind`) so mobile shells and local harnesses can query a paired peer's redacted audit log over ChaCha20-Poly1305 AEAD (`403 PEER_NOT_AUTHORIZED` when `PairedUnauth`, `200 OK` when `Authorized`, `403 PEER_REVOKED` when `Revoked`).

## 2. Honest Environmental Findings (Unattended OS Boundaries)

### Finding A — iOS 18 Local Network Privacy on Wi-Fi LAN (`errno 65 / EHOSTUNREACH`)
- Command: `MGO_D2_MAC_LAN_IP=192.168.124.243 python3 examples/scripts/verify-ios-d2-to-mac.py`
- Diagnostic facts captured on the physical iPhone 12 Pro (`getifaddrs` + raw POSIX `connect()`):
  - iPhone `en0` IPv4: `192.168.124.7` (same `/24` LAN as Mac `en0` `192.168.124.243`; macOS firewall disabled).
  - Raw POSIX `connect(192.168.124.243:17342)` returned `connect_rc: -1, errno: 65, strerror: "No route to host"` in **`1 ms`**, and Ed25519 UDP LAN multicast discovery received `0` beacons (`lan_beacon_discovered: false`).
  - This is standard iOS 14–18 Local Network Privacy enforcement (`NSLocalNetworkUsageDescription`): iOS blocks all RFC1918 LAN sockets from a newly installed app until a human taps **Allow** on the system permission alert (which we strictly do NOT bypass).
- Running over Apple's wired CoreDevice USB IPv6 tunnel (`fdbb:6b2f:fe4d::1` → `[fdbb:6b2f:fe4d::2]:17342`) established genuine physical iPhone-to-Mac TCP/HTTP/WebSocket connectivity without bypassing any permission prompt.

### Finding B — Host Mac Console Lock Screen (`CGSSessionScreenIsLocked = 1`)
- Checked via `CGSessionCopyCurrentDictionary()`: `"CGSSessionScreenIsLocked": 1` (locked since `1796930989`), `AXIsProcessTrusted = true`.
- While locked, macOS WindowServer does not route synthetic `CGEventPost` pointer/keyboard events to user-session windows (`macos-scratch-window.swift`), and `screencapture` captures the static lock screen (`29,765` bytes PNG).
- Consequently, remote `tap` and `text` decrypted and executed on the Mac daemon (`status: "sent"`, audited as `remote_action`), but the scratch window honestly received `mouse_down_count: 0`, `key_down_count: 0`, and `verified_effect: "unchanged"`. Because scratch-window receipts were not confirmed, `D13` is **not** marked `verified` in `docs/phase1-matrix.md`.

## 3. Exact Real-Hardware Measurements (Physical iPhone 12 Pro ↔ Physical Mac over CoreDevice USB IPv6 Tunnel)

Command:
```bash
MGO_D2_MAC_LAN_IP="fdbb:6b2f:fe4d::2" python3 examples/scripts/verify-ios-d2-to-mac.py
```

| Verification Stage | Status | Exact Observed Result |
|---|---|---|
| 6-Digit X25519 Mutual-Consent Pairing (`mgo_mobile_pair_confirm_json`) | **PASS** | RTT **`9 ms`**, `remote_state_after_pair: "paired_unauth"`, `local_registered: true` |
| Remote Mac Device Discovery | **PASS** | `remote:node-f75d2ac5:desktop:macos-local`, `1440×900`, `is_mock: false`, RTT **`1,667 ms`** |
| `PairedUnauth` Fail-Closed — Observe | **PASS** | **`HTTP 403`** / **`PEER_NOT_AUTHORIZED`** |
| `PairedUnauth` Fail-Closed — Live Mirror WS | **PASS** | **`closed_without_frames: true`** (`init_received: false`, `frames_received: 0`) |
| `PairedUnauth` Fail-Closed — Remote Action | **PASS** | **`HTTP 403`** / **`PEER_NOT_AUTHORIZED`** |
| `PairedUnauth` Fail-Closed — Remote Audit | **PASS** | **`HTTP 403`** / **`PEER_NOT_AUTHORIZED`** |
| Explicit Mac Authorization (`observe` + `control`) | **PASS** | `POST /api/v2/peer/authorize` → `HTTP 200`, `state: "authorized"` |
| Authorized ChaCha20-Poly1305 AEAD Live Mirror WS | **PASS** | `init_received: true`, `codec: "png"`, `1440×900`, `is_mock: false`, `2/2` valid decrypted PNG frames (`29,765` bytes), `first_frame_ms: 3,575 ms` |
| Authorized ChaCha20-Poly1305 AEAD Remote Observe | **PASS** | `HTTP 200`, `1440×900`, `is_mock: false`, `png_base64_len: 38,372`, RTT **`3,469 ms`** |
| Authorized AEAD Remote Tap + Replay Idempotency | **PARTIAL (Mac Locked)** | `status: "sent"`, `tap_rtt_ms: 5,827 ms`, **`tap_replay_deduplicated: true`**, `verified_effect: "unchanged"` (`mouse_down_count: 0` due to `CGSSessionScreenIsLocked = 1`) |
| Authorized AEAD Remote Text (`"mgo-d2-ios"`) | **PARTIAL (Mac Locked)** | `status: "sent"`, `text_rtt_ms: 5,789 ms`, `verified_effect: "unchanged"` (`key_down_count: 0` due to `CGSSessionScreenIsLocked = 1`) |
| Authorized AEAD Remote Audit | **PASS** | `HTTP 200`, `entries_count: 6`, `has_remote_action: true`, `has_remote_mirror_open: true`, **`redacted_free_text: true`** (`"mgo-d2-ios"` absent) |
| **0ms Mac Human Preemption** | **PASS** | Mac local `human/takeover` (`fence_epoch: 2`) → iPhone AI tap immediately rejected with **`HTTP 409`** / **`HUMAN_CONTROL_ACTIVE`** |
| **0ms Peer Revocation (Active Stream + Control + Audit)** | **PASS** | Mac `peer/revoke` → **active AEAD mirror WS terminated in `14 ms`** (`active_stream_terminated: true`); subsequent action rejected with **`HTTP 403`** / **`PEER_REVOKED`** in **`9 ms`**; subsequent remote audit rejected with **`HTTP 403`** / **`PEER_REVOKED`** |
| Complete Redacted JSONL Audit (Both Nodes) | **PASS** | iPhone: `9/9` (`coverage_complete: true`, `all_is_mock_false: true`, `jsonl_redacted: true`); Mac: `12/12` (`coverage_complete: true`, `gaps: []`, `jsonl_lines: 12`, `jsonl_redacted: true`, `all_is_mock_false: true`) |

## 4. Exact Steps to Complete Full `D13` Promotion Once Mac Is Unlocked

1. Unlock the host Mac screen (`CGSSessionScreenIsLocked = 0`).
2. (Optional, for Wi-Fi LAN & Ed25519 UDP discovery verification) Tap **Allow** once on the iPhone 12 Pro's Local Network permission prompt for `mgo`, then run without `MGO_D2_MAC_LAN_IP`:
   ```bash
   python3 examples/scripts/verify-ios-d2-to-mac.py
   ```
   (Or run immediately over the wired CoreDevice USB IPv6 tunnel once the Mac is unlocked:)
   ```bash
   MGO_D2_MAC_LAN_IP="fdbb:6b2f:fe4d::2" python3 examples/scripts/verify-ios-d2-to-mac.py
   ```
3. Confirm `passed: true`, `scratch_window.verified: true` (`mouse_down_count >= 1`, `received_text` contains `"mgo-d2-ios"`), and `tap_verified_effect == "confirmed"`, then promote row `39` (`D13: iOS → macOS`) in `docs/phase1-matrix.md` to `verified` (`4/56`).
