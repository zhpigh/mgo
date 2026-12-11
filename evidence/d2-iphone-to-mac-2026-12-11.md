# Real-Device Verification Evidence — D13 (`iOS → macOS` Bidirectional Cross-Device Control)

- **Date**: 2026-12-11
- **Branch**: `feat/v2-real-d13-iphone-to-mac`
- **Base Commit SHA**: `ed0d961b696fbf3b07d6aae3b25a77dd5ff67296` (PR #66, `origin/master`)
- **Authoritative Matrix Row**: **`D13`** (`D (Mobile → Desktop): iOS → macOS`, row 39 in [`docs/phase1-matrix.md`](../docs/phase1-matrix.md); note `D2` in the 56-link table is `macOS → Linux`, which remains untouched as `awaiting_hardware`)
- **Verification Status**: **FULL REAL-HARDWARE VERIFIED — MATRIX ROW `D13` PROMOTED TO `verified` (`7/56`)**
  - Executed cleanly end-to-end (`is_mock: false`) from physical **iPhone 12 Pro (iOS 18.7.8)** running freshly compiled `ed0d961` `MgoApp.app` (`libmgo_mobile_ffi.a`) to an **unlocked physical macOS 15.8.1** (`CGSSessionScreenIsLocked = 0`, `AXIsProcessTrusted = true`).
  - Verified every security, cryptographic, visual, control, preemption, revocation, and audit invariant: Ed25519 UDP discovery (`beacon_discovered: true`), 6-digit X25519 mutual-consent pairing, 4-channel `PairedUnauth` fail-closed (`403`), mandatory ChaCha20-Poly1305 AEAD live `1440×900` mirror & observe, genuine unlocked-Mac isolated Cocoa scratch-window click/text receipts (`mouse_down_count: 1`, `key_down_count: 10`, `received_text: "mgo-d2-ios"`, `EffectVerdict::Confirmed`), 0ms Mac human preemption (`409 HUMAN_CONTROL_ACTIVE`), 0ms peer revocation (`46 ms` active stream termination + `403 PEER_REVOKED`), complete dual-node redacted JSONL audits, **PR #66 live cross-peer AEAD-encrypted `403 APPROVAL_REQUIRED` with target `approval_id`**, and **real macOS Calculator control (`1024+2048=3072`, `EffectVerdict::Confirmed`)**.
- **Mock Mode**: **NO** (`is_mock: false` on both physical iPhone 12 Pro and physical Mac)
- **Privacy & Safety**: Zero screenshots or free-text payloads committed to git or persisted in audit logs; only isolated Cocoa scratch window (`120,120,420,260`), macOS Calculator (`com.apple.calculator`, cleanly quit immediately after proof), and iPhone Settings (`com.apple.Preferences`) were touched; owner's live `mgo daemon :17320`, `mgo.app`, and non-mgo iPhone apps remained completely undisturbed; all ephemeral daemons (`17341`/`17342`/`17345`, `17370`/`17372`/`17375`) and `caffeinate` terminated cleanly.

## 1. Hardware, Toolchain & Network Environment

| Component | Exact Observed Value |
|---|---|
| Controller Physical Device | **iPhone 12 Pro (`iPhone13,3`)**, `詹平的iPhone`, iOS `18.7.8 (22H352)`, UDID `00008101-000D0D9622B9003A`, CoreDevice `0BC313A8-6B18-5A5F-AFD6-2E0EC9B83797` |
| Controller Binary | Signed `MgoApp.app` (`arm64`, statically linked `target/aarch64-apple-ios/release/libmgo_mobile_ffi.a` built from `ed0d961`, Team `356AA8M2D4`, `com.zhpigh.mgo.iosrunner.host`) launched via `xcrun devicectl device process launch --console` |
| Target Physical Host | **macOS `15.8.1`** (`Build 24H32`, `arm64`, `1440×900`, `AXIsProcessTrusted = true`, `CGSSessionScreenIsLocked = 0`, `OnConsole = 1`) |
| Rust / Xcode Toolchain | `rustc 1.98.0 (88d9e12ae 2026-08-18)`, `Xcode 26.3 (Build 17C529)`, `Apple Swift 6.2.4` |
| Target Ephemeral Daemons | D13 Suite: `./target/debug/mgo daemon --bind 127.0.0.1:17341 --peer-bind [fd44:9385:8d10::2]:17342 --node-name Mac-D2-Target`<br>PR #66 + Calculator Proof: `./target/debug/mgo daemon --bind 127.0.0.1:17370 --peer-bind [fd44:9385:8d10::2]:17372 --node-name Mac-D13-Calc` |
| Transport (Primary Verified) | Wired USB CoreDevice IPv6 tunnel: iPhone `fd44:9385:8d10::1` ↔ Mac `utun` `[fd44:9385:8d10::2]` (with Ed25519 UDP LAN multicast beacon observed in `532 ms`) |
| Transport Boundary (Wi-Fi RFC1918 TCP) | iPhone `en0` `192.168.31.45` → Mac `en0` `192.168.31.40:17342` returned `errno: 65 / No route to host` (standard iOS 18 Local Network Privacy enforcement when unattended without tapping "Allow"; never bypassed) |

## 2. Full Unlocked-Mac D13 Verification Suite (`verify-ios-d2-to-mac.py`, `passed: true`, exit `0`)

Command:
```bash
MGO_D2_MAC_LAN_IP="fd44:9385:8d10::2" python3 examples/scripts/verify-ios-d2-to-mac.py
```

| Verification Stage | Status | Exact Observed Result |
|---|---|---|
| Ed25519 UDP LAN Discovery Beacon | **PASS** | `beacon_discovered: true`, `discovered_peers_count: 1`, `wait_ms: 532 ms` |
| 6-Digit X25519 Mutual-Consent Pairing (`mgo_mobile_pair_confirm_json`) | **PASS** | RTT **`8 ms`**, `remote_state_after_pair: "paired_unauth"`, `local_registered: true` |
| Remote Mac Device Discovery | **PASS** | `remote:node-f4c0a44b:desktop:macos-local`, `1440×900`, `is_mock: false`, RTT **`1,971 ms`** |
| `PairedUnauth` Fail-Closed — Observe | **PASS** | **`HTTP 403`** / **`PEER_NOT_AUTHORIZED`** |
| `PairedUnauth` Fail-Closed — Live Mirror WS | **PASS** | **`closed_without_frames: true`** (`init_received: false`, `frames_received: 0`) |
| `PairedUnauth` Fail-Closed — Remote Action | **PASS** | **`HTTP 403`** / **`PEER_NOT_AUTHORIZED`** |
| `PairedUnauth` Fail-Closed — Remote Audit | **PASS** | **`HTTP 403`** / **`PEER_NOT_AUTHORIZED`** |
| Explicit Mac Authorization (`observe` + `control`) | **PASS** | `POST /api/v2/peer/authorize` → `HTTP 200`, `state: "authorized"` |
| Authorized ChaCha20-Poly1305 AEAD Live Mirror WS | **PASS** | `init_received: true`, `codec: "png"`, `1440×900`, `is_mock: false`, `2/2` valid decrypted PNG frames (`355,674` bytes, unlocked desktop; `non_black_ratio: 0.8641` at RGB>12 dark-theme desktop threshold), `first_frame_ms: 4,042 ms` |
| Authorized ChaCha20-Poly1305 AEAD Remote Observe | **PASS** | `HTTP 200`, `1440×900`, `is_mock: false`, `png_base64_len: 788,584`, RTT **`6,459 ms`** |
| Authorized AEAD Remote Tap + Replay Idempotency | **PASS** | `status: "sent"`, **`verified_effect: "confirmed"`** (`changed_pixels: 36,900`, `cluster_pixels: 36,309`, `cluster_bbox: [190, 185, 470, 315]`), `tap_rtt_ms: 8,654 ms`, **`tap_replay_deduplicated: true`** |
| Authorized AEAD Remote Text (`"mgo-d2-ios"`) | **PASS** | `status: "sent"`, **`verified_effect: "confirmed"`** (`changed_pixels: 37,272`, `cluster_pixels: 36,559`, `cluster_bbox: [190, 185, 470, 315]`), `text_rtt_ms: 7,226 ms` |
| Isolated Cocoa Scratch-Window Receipts (`120,120,420,260`) | **PASS** | **`verified: true`**, **`mouse_down_count: 1`** @ **`[330, 250]`**, **`key_down_count: 10`**, **`received_text: "mgo-d2-ios"`** |
| Authorized AEAD Remote Audit | **PASS** | `HTTP 200`, `entries_count: 6`, `has_remote_action: true`, `has_remote_mirror_open: true`, **`redacted_free_text: true`** (`"mgo-d2-ios"` absent) |
| **0ms Mac Human Preemption** | **PASS** | Mac local `human/takeover` (`fence_epoch: 2`, `session_id: f854cae2-1bb0-4da3-a7f8-76b4b0d85671`) → iPhone AI tap immediately rejected with **`HTTP 409`** / **`HUMAN_CONTROL_ACTIVE`** |
| **0ms Peer Revocation (Active Stream + Control + Audit)** | **PASS** | Mac `peer/revoke` → **active AEAD mirror WS terminated in `46 ms`** (`active_stream_terminated: true`); subsequent action rejected with **`HTTP 403`** / **`PEER_REVOKED`** in **`10 ms`**; subsequent remote audit rejected with **`HTTP 403`** / **`PEER_REVOKED`** |
| Complete Redacted JSONL Audit (Both Nodes) | **PASS** | iPhone: `9/9` (`coverage_complete: true`, `all_is_mock_false: true`, `jsonl_redacted: true`); Mac: `12/12` (`coverage_complete: true`, `gaps: []`, `jsonl_lines: 12`, `jsonl_redacted: true`, `all_is_mock_false: true`) |

## 3. Real Mac Calculator Control & PR #66 AEAD-403 Live Proof (`MGO_IOS_VERIFY_MODE=d2_calc`, `passed: true`)

Executed over isolated ephemeral ports (`17370`/`17372`/`17375`, `node-23a47131`, live `:17320` untouched) from the physical iPhone 12 Pro's embedded `MgoApp.app` daemon targeting `remote:node-23a47131:desktop:macos-local`:

| Check | Status | Exact Observed Result |
|---|---|---|
| **PR #66 Live Cross-Peer High-Risk Gate** (`LaunchApp("com.apple.settings")`, unapproved) | **PASS** | Returned **AEAD-encrypted `HTTP 403`** / **`APPROVAL_REQUIRED`** (`5,720 ms`), decrypted on iPhone 12 Pro with `approval_id: 7abe4c9a-9601-47ea-92bd-1acd148b91e2`, `target_node_id: "node-23a47131"`, `target_device_id: "desktop:macos-local"`, matching Mac target `/api/v2/approvals/pending` `pending_id` verbatim |
| Remote `LaunchApp("com.apple.calculator")` | **PASS** | `HTTP 200`, `status: "sent"`, **`verified_effect: "confirmed"`** (`changed_pixels: 171,477`, `cluster_pixels: 140,566`, `cluster_bbox: [269, 156, 1170, 716]`, `10,542 ms`) |
| Remote `Text("1024+2048=")` | **PASS** | `HTTP 200`, `status: "sent"`, **`verified_effect: "confirmed"`** (`changed_pixels: 329`, `cluster_pixels: 177`, `cluster_bbox: [439, 104, 462, 113]`, `7,860 ms`); macOS Calculator displayed **`1024+2048`** → **`3072`** (confirmed via ephemeral window-scoped capture outside git; Calculator cleanly quit immediately after) |
| Mac Target Audit | **PASS** | `mac_audit_total: 6`, `mac_audit_complete: true` |

## 4. Same-Commit (`ed0d961`) B2 & C2 Real-Hardware Regression Sanity Checks

- **B2 (`macOS → iOS`, live `:17320` + native `mgo.app`)**:
  - Verified live `mgo.app` (`localizedName == "mgo"`, `bundleIdentifier == "dev.mgo.desktop"`, window `341×720`) actively mirroring iPhone 12 Pro (`frames_sent_delta: 204`, **`frames_dropped_delta: 0`**, `ws_latency_p50_ms: 1`, `ws_latency_p95_ms: 6`).
  - Unapproved `LaunchApp("com.apple.Preferences")` (`app_id: "com.apple.settings"`) → **`HTTP 403 / APPROVAL_REQUIRED`** (`2 ms`) → HMAC-SHA256 approval issued (`pending_id: fb115b66-7309-457f-8feb-e6a10815bc8f`) → approved launch **`EffectVerdict::Confirmed`** (`changed_pixels: 2,772,748`, `2,047 ms`) → `Key("Home")` **`EffectVerdict::Confirmed`** (`changed_pixels: 2,850,225`, `2,189 ms`) → 0ms human preemption (**`HTTP 409 / HUMAN_CONTROL_ACTIVE` in `0 ms`**).
- **C2 (`iOS → iOS`, `MgoApp.app` compiled from `ed0d961` on iPhone 12 Pro)**:
  - `passed: true`, `is_mock: false`, `discover_rtt_ms: 6`, live loopback mirror `1170×2532` (`2/2` PNG frames, `first_frame_ms: 186 ms`), `LaunchApp("com.apple.Preferences")` **`EffectVerdict::Confirmed`** (`changed_pixels: 1,414,384`, `460 ms`, `replay_deduplicated: true`), in-Settings on-device observe `HTTP 200` (`ui_nodes: 4`), `Home` **`EffectVerdict::Confirmed`** (`changed_pixels: 2,707,257`, `1,080 ms`), 0ms human preemption (`takeover_rtt_ms: 1 ms`, `HTTP 409 / HUMAN_CONTROL_ACTIVE` in `6 ms`), and `12/12` redacted on-device JSONL audit (`coverage_complete: true`, `jsonl_no_png_leak: true`).

## 5. Harness Fixes Discovered During Real-Hardware Closure

1. **`examples/scripts/verify-ios-d2-to-mac.py`**: Updated scratch-window startup reader to scan bounded stdout lines until `event == "ready"` rather than assuming the very first line is always `ready` (resilient against early focus/input events during the 200ms WindowServer settle window).
2. **`mobile/ios/MgoApp/MgoVerifyDriver.swift`**: Added in-memory `non_black_ratio` computation inside `WsMirrorProbe` on decrypted AEAD mirror PNG frames, added opt-in `MGO_IOS_VERIFY_MODE=d2_calc` for PR #66 AEAD-403 + real Calculator verification, and added opt-in `MGO_C2_INCLUDE_SETTINGS_PNG=1` for ephemeral C2 observe PNG verification (off by default; zero on-device persistence).

## 6. Historical Note & Remaining Scope Boundaries

- Prior run on `a63dd05` (PR #47) ran against a locked Mac console (`CGSSessionScreenIsLocked = 1`), where `D13` was honestly withheld at `awaiting_hardware`; this unlocked-Mac run on `ed0d961` closes all remaining scratch-window, visual-effect, and PR #66 AEAD-403 receipts, promoting `D13` to **`verified`** (`7/56`).
- **Wi-Fi RFC1918 LAN Boundary**: Direct TCP from iPhone `en0` (`192.168.31.45`) to Mac `en0` (`192.168.31.40`) remains gated by iOS 18 Local Network Privacy (`errno 65`) until a user taps **Allow** on the iOS system prompt; wired CoreDevice USB IPv6 tunneling (`fd44:9385:8d10::1` ↔ `[fd44:9385:8d10::2]`) provides genuine physical iPhone ↔ Mac network connectivity without bypassing any OS permission gate.
