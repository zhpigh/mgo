# Real-Host Hardware Evidence: A1 (macOS → macOS Local Desktop)

- **Date**: 2026-12-10
- **Link Verified**: **A1** (Direction A: Desktop → Self, `macOS → macOS`, `desktop:macos-local`)
- **Matrix Progress**: `1/42` real-device verified (`1/6` local, `0/36` cross-device, `0/4` P0)
- **Verified Commit SHA**: `b35a2da05ba1bdb144a87873200ce37e2e7fd841` (branched from `master` at `fb72c0d`)
- **Host Environment**:
  - OS: `macOS 15.8.1` (`Build 24H32`)
  - Arch: `arm64`
  - Display: `1440x900` logical (`2880x1800` Retina 2x physical scaled to 1:1 logical CG coordinates)
  - TCC Accessibility: `AXIsProcessTrusted() == true` (read-only probe; no TCC prompts or modifications)
  - Toolchains: `rustc 1.98.0 (88d9e12ae 2026-08-18)`, `cargo 1.98.0`, `Apple Swift 6.2.4`, `Python 3.11.9`

## Safety Isolation

- **Zero user-app side effects**: Every pointer and keyboard event targeted exclusively an isolated, floating Cocoa scratch window (`examples/scripts/macos-scratch-window.swift`) placed at CoreGraphics rect `[120, 120, 420, 260]` (center `[330, 250]`, `.floating` level, `.accessory` activation policy).
- No user apps, files, accounts, or TCC permissions were touched or modified.
- Zero raw screenshot frames or sensitive text were persisted.
- Process hygiene check after teardown confirmed `ZERO_LEFTOVER_PROCESSES`.

---

## 1. Repeatable Self-Contained Real-Host Verifier (`mgo verify --device macos-local --json`)

Command:
```sh
./target/debug/mgo verify --device macos-local --json
```

Raw JSON Output (`exit 0`, `is_mock: false`, `duration_ms: 14735`, `ws_active_p95_ms: 274`):
```json
{
  "is_mock": false,
  "target_device_id": "desktop:macos-local",
  "passed": true,
  "duration_ms": 14735,
  "ws_frames_received": 3,
  "ws_active_p95_ms": 274,
  "audit_entries": 15,
  "audit_coverage_complete": true,
  "scratch_summary": {
    "center": [
      330,
      250
    ],
    "cg_rect": [
      120,
      120,
      420,
      260
    ],
    "key_down_count": 28,
    "mouse_down_count": 2,
    "pid": 87078,
    "received_text": "mgo-a1-ok confirm_payment 42"
  },
  "checks": [
    {
      "id": "1_discover_and_session",
      "passed": true,
      "detail": "device=desktop:macos-local state=Ready size=1440x900 is_mock=false s1=603998d7-320e-429a-b357-5030d9313b60 s2=c1fb3223-89cd-4193-ac15-9d436758216d"
    },
    {
      "id": "2_observe_and_live_mirror_ws",
      "passed": true,
      "detail": "observe=1440x900 captured_at_ms=1796917938087 ws_init=true ws_frames=3 ws_p95_ms=274 last_ts=1796917940838"
    },
    {
      "id": "3_ai_tap_text_effect_and_idempotency",
      "passed": true,
      "detail": "tap_confirmed=true tap_dedup=true native_click=true text_confirmed=true native_text=true"
    },
    {
      "id": "4_high_risk_content_bound_approval",
      "passed": true,
      "detail": "rejected_without_token=true accepted_with_token=true"
    },
    {
      "id": "5_outcome_unknown_sealed",
      "passed": true,
      "detail": "first_unknown=true retry_sealed_dedup=true"
    },
    {
      "id": "6_cross_session_0ms_human_preemption_and_release",
      "passed": true,
      "detail": "s1_fence 1->2->3 s2_fence 2->3->4 native_human_click=true blocked_human=true released_idle=true"
    },
    {
      "id": "7_audit_journal_and_coverage",
      "passed": true,
      "detail": "entries=15 coverage_complete=true redacted=true all_is_mock_false=true"
    }
  ]
}
```

---

## 2. Live Non-Mock Daemon Driven by CLI (`mgo --json`), MCP (`mgo mcp`), and Custom Script

Command:
```sh
MGO_BIN=./target/debug/mgo python3 examples/scripts/verify-macos-a1.py
```

Raw JSON Output (`exit 0`, `is_mock: false`, ephemeral loopback `http://127.0.0.1:56829`):
```json
{
  "passed": true,
  "is_mock": false,
  "device_id": "desktop:macos-local",
  "daemon_url": "http://127.0.0.1:56829",
  "doctor": {
    "host_platform": "macos",
    "adb_path": "/Users/zhanping/Library/Android/sdk/platform-tools/adb",
    "scrcpy_server_path": "/opt/homebrew/share/scrcpy/scrcpy-server",
    "ffmpeg_path": "/opt/homebrew/bin/ffmpeg",
    "hdc_path": null,
    "android_devices_total": 0,
    "android_devices_ready": 0,
    "android_devices_unauthorized": 0,
    "macos_accessibility_trusted": true,
    "macos_display_size": [
      1440,
      900
    ],
    "daemon_url": "http://127.0.0.1:56829",
    "daemon_reachable": true
  },
  "device_descriptor": {
    "id": "desktop:macos-local",
    "name": "macOS Local Desktop",
    "platform": "macos",
    "target_kind": "local_desktop",
    "state": "ready",
    "is_mock": false,
    "width": 1440,
    "height": 900,
    "node_id": "node-d52cc7f9",
    "capabilities": {
      "video_stream": true,
      "screenshot_rgba": true,
      "ui_tree": false,
      "touch": false,
      "pointer": true,
      "keyboard": true,
      "text_input": true,
      "launch_app": true,
      "clipboard_readback": false,
      "human_preemption": true
    },
    "detail": "TCC Accessibility trusted"
  },
  "cli": {
    "observe": {
      "width": 1440,
      "height": 900,
      "captured_at_ms": 1796917950808,
      "png_base64_len": 963292,
      "is_mock": false
    },
    "tap_effect": "confirmed",
    "tap_cluster_pixels": 36309,
    "tap_idempotent_dedup": true,
    "text_effect": "confirmed",
    "text_cluster_pixels": 36579
  },
  "mcp": {
    "tools_count": 12,
    "tap_effect": "confirmed",
    "tap_cluster_pixels": 35810,
    "tap_idempotent_dedup": true,
    "text_effect": "confirmed",
    "text_cluster_pixels": 35812
  },
  "preemption": {
    "s1_fence_after_takeover": 5,
    "s2_fence_before": 2,
    "s2_fence_after": 3,
    "s2_blocked_code": "HUMAN_CONTROL_ACTIVE",
    "s1_released_owner": "idle",
    "s2_released_owner": "idle"
  },
  "audit": {
    "total_entries": 17,
    "coverage_complete": true,
    "redacted_free_text": true,
    "all_is_mock_false": true
  },
  "scratch_window": {
    "cg_rect": [
      120,
      120,
      420,
      260
    ],
    "center": [
      330,
      250
    ],
    "mouse_down_count": 2,
    "mouse_down_points": [
      [
        330,
        250
      ],
      [
        340,
        250
      ]
    ],
    "key_down_count": 13,
    "received_text": "mgo-a1-ok+mcp"
  }
}
```

---

## 3. Quality Gate Verification

All local workspace checks passed with exit code `0`:
- `cargo fmt --all -- --check`
- `cargo clippy --workspace --all-targets -- -D warnings`
- `cargo test --workspace` (32 passed, 0 failed)
- `cargo run -p mgo-cli -- verify --mock --json` (8/8 checks passed, `is_mock: true`)

## 4. Honest Limitations & Scope Boundaries

- Only **A1 (`macOS → macOS` local desktop)** is verified by this evidence. All other 41 links (including all 4 P0 phone links B1/B2/B4/B5, Windows/Linux desktop A2/A3, mobile-self C1-C3, and paired remote peer D1-D27) remain **unverified**.
- `MacosDesktopBackend` currently uses bounded `screencapture -x -m -t png` + `sips` logical scaling (~274ms WS frame P95) rather than continuous ScreenCaptureKit H.264, and `ui_tree` / `clipboard_readback` remain `false`.
- `Action::LaunchApp` bundle ID validation and fail-closed rejection of invalid bundle IDs were verified via unit tests; no real user application was launched during hardware testing to preserve strict zero-side-effect isolation.
