---
name: mgo-control
description: Observe and control any local desktop, attached phone, local mobile runtime, or paired remote mgo node across all 7 OSes (4 desktop + 3 mobile, 4 unified directions, 56 directed links) via mgo mcp, scriptable CLI (--json), or custom loopback scripts—starting with mgo doctor --json pre-flight and strictly enforcing 0ms human preemption, daemon-signed HMAC-SHA256 approvals, OutcomeUnknown sealing, pairing != authorization, and per-device concurrency isolation.
---

# mgo Control Skill

Use **`mgo`** (strictly lowercase product name across all platforms) to observe and control **any** discovered target across **all 7 OSes (4 desktop + 3 mobile)** and **4 unified directions (56 directed links)** through one local `mgo-daemon` session, fencing, approval, and redacted-audit model.

## Supported Platforms & Unified Directions (7 OSes · 56 Links)

- **4 Desktop OSes**:
  - **macOS** (`desktop:macos-local`) — CoreGraphics + `screencapture` + read-only TCC check
  - **Linux** (`desktop:linux-local`) — X11 (`x11rb` + `XTEST`) and Wayland `xdg-desktop-portal` (observation via portal/`grim`; input fails closed until RemoteDesktop consent or X11)
  - **Windows** (`desktop:windows-local`) — Win32 GDI + `SendInput` (secure desktop / UAC fails closed)
  - **HarmonyOS Desktop (`2in1`)** (`platform: "harmonyos-desktop"`) — unified HarmonyOS `mgo` app (`2in1` desktop) or `hdc` + `uitest`
- **3 Mobile OSes**:
  - **iOS** (`ios:<UDID>` / `mobile-self:ios`) — CoreMediaIO USB video + MIT `ios-runner` XCUITest (`/var/run/usbmuxd` or Windows AMDS `127.0.0.1:27015`); on-device `mgo` app
  - **Android** (`android:<SERIAL>` / `mobile-self:android`) — `adb` + `scrcpy-server`; on-device `mgo` app
  - **HarmonyOS Mobile** (`harmony:<TARGET>` / `mobile-self:harmonyos`) — `hdc` + `uitest`; on-device `mgo` app

| Direction | Relationship | `target_kind` |
|---|---|---|
| **A** | Desktop → Local Desktop | `local_desktop` |
| **B** | Desktop → Attached Phone (USB / LAN) | `attached_phone` |
| **C** | Phone → Local Mobile App | `local_mobile` |
| **D** | Phone ↔ Desktop / Cross-Device Peer Mesh (ChaCha20-Poly1305 AEAD) | `paired_remote` |

## 4 First-Class AI Harness Surfaces

1. **MCP Server (`mgo mcp`, 14 stdio JSON-RPC 2.0 tools — preferred for AI harnesses)**:
   - Tools (14): `mgo_devices`, `mgo_open_session`, `mgo_session_status`, `mgo_observe`, `mgo_ai_acquire`, `mgo_action`, `mgo_launch_app`, `mgo_human_takeover`, `mgo_human_release`, `mgo_peer_list`, `mgo_peer_pair`, `mgo_audit`, `mgo_metrics`, `mgo_doctor`.
   - Client config snippet:
     ```json
     {
       "mcpServers": {
         "mgo": {
           "command": "mgo",
           "args": ["mcp", "--daemon-url", "http://127.0.0.1:17320"]
         }
       }
     }
     ```
2. **Agent Skill (`skills/mgo-control/SKILL.md`)**:
   - Portable operational runbook and safety contract (companion pre-flight helper in repo: `skills/mgo-control/scripts/preflight.sh`).
3. **Scriptable CLI (`mgo ... --json`)**:
   - Every subcommand supports `--json` and predictable exit codes (`0` on success, non-zero on error or rejected control):
     `doctor` (`--strict`), `stats`, `devices`, `sessions` (`list`/`open`/`status`/`close`), `observe`, `action` (`tap`/`swipe`/`key`/`text`/`launch-app`/`home`/`back`), `approve`, `takeover`, `release`, `audit`, `peer` (`discover`/`init`/`confirm`/`authorize`/`list`/`revoke`; alias `pair`), `ui` (alias `desktop`), `daemon`, `verify`, `mcp`.
4. **Custom Scripts & Loopback HTTP/WS API (`examples/scripts/`)**:
   - Loopback REST v2 (`/api/v2/*`) and live mirror WebSocket (`/ws/v2/sessions/{id}/mirror`), with ready-to-run references:
     - `examples/scripts/drive-target.sh` (Shell + CLI `--json`)
     - `examples/scripts/mcp-smoke.py` (Python MCP stdio)
     - `examples/scripts/mcp-smoke.mjs` (Node.js MCP stdio)
     - `examples/scripts/verify-macos-a1.py` (macOS CLI + MCP verification)
     - `examples/scripts/verify-ios-d2-to-mac.py` (Cross-device peer verification)

## Mandatory Pre-Flight & Observe-First Workflow

Always run read-only diagnostics and discovery before opening sessions or mutating any target:

1. **Pre-flight diagnostics (read-only)**:
   ```sh
   mgo doctor --json
   ```
   - Or MCP `mgo_doctor` (bounded read-only diagnostics).
   - Inspect `host`, `android`, `ios`, `harmonyos`, `runtime`, and `checks[]` (`{ component, status: "ok"|"warn"|"missing", summary, fix_hint }`).
   - Default `mgo doctor --json` exits `0` even on headless hosts without attached phones; pass `--strict` only when missing dependencies should fail fast with exit code `1`.
   - If `runtime.daemon_reachable` is `false`, start `mgo daemon` (add `--peer-bind 0.0.0.0:17321` for LAN peer discovery, or `--mock` for synthetic testing).
2. **Discover targets (read-only)**:
   ```sh
   mgo devices --json
   ```
   - Or MCP `mgo_devices`. Inspect `state == "ready"`, `platform`, `target_kind`, `capabilities`, and `is_mock`.
   - For Direction D remote nodes, discover LAN peers with `mgo peer discover --json`.
3. **Open a per-device fenced session**:
   - MCP `mgo_open_session(device_id)` or `mgo sessions open --device <device_id> --json`.
4. **Observe first (read-only)**:
   - MCP `mgo_observe(session_id)` or `mgo observe --session <session_id> --json`.
   - Safe even while a human holds control.
5. **Acquire AI lease**:
   - MCP `mgo_ai_acquire(session_id, actor)` -> returns `lease_id` and monotonic `fence_epoch`.
6. **Execute fenced, idempotent action**:
   - MCP `mgo_action(session_id, lease_id, expected_fence_epoch, operation_id, action)` / `mgo_launch_app(session_id, app_id)` or `mgo action --session <session_id> --operation-id <uuid> <kind> --json`.
   - Generate one UUID `operation_id` per logical intent. Reuse the exact same `operation_id` only to query a cached result.
   - Inspect `outcome.status` (`sent`, `not_sent`, `outcome_unknown`) and `outcome.verified_effect` (`confirmed`, `unchanged`, `ambiguous`, `skipped`).
7. **Verify redacted audit coverage & live telemetry**:
   - MCP `mgo_audit(session_id)` or `mgo audit --session <session_id> --json`.
   - MCP `mgo_metrics` or `mgo stats --json` for real-time redacted daemon telemetry (uptime, active sessions, frames sent/dropped, WS p50/p95 ms, pending approvals, audit bytes; zero secrets/tokens).

## Mandatory Security Invariants (Fail-Closed)

### 1. `HUMAN_CONTROL_ACTIVE` (0ms Human Preemption)
- Any human takeover (`mgo takeover`) or pointer/key/touch input immediately preempts AI control in 0ms and increments monotonic `fence_epoch` (locally and across paired remote nodes).
- On `HUMAN_CONTROL_ACTIVE` or `STALE_FENCE`:
  - **Stop mutating that session immediately.**
  - **NEVER** call `mgo_human_release` or `mgo release` on your own unless the human explicitly asks you to resume.
  - Read-only `mgo_observe` and `mgo_session_status` remain safe while waiting.

### 2. `APPROVAL_REQUIRED` (Daemon-Issued Single-Use HMAC-SHA256 `mgo approve`)
- High-risk apps and payloads (payments, transfers, account deletion, system settings, destructive shell commands) fail closed with `APPROVAL_REQUIRED` and the expected SHA-256 content digest.
- Present the exact target device, `app_id`, and action to the human for explicit consent.
- Only after explicit human approval, issue a daemon-signed single-use HMAC-SHA256 `ApprovalToken` (short TTL: default 60s, max 300s, bound to `device_id`, `app_id`, `action_kind`, `payload_digest`, `nonce`, `expires_at_ms`):
  ```sh
  mgo approve --session <session_id> --app-id <app_id> <action> --json
  ```
- Pass the exact issued token JSON to `mgo action --approval-token '<token_json>'` (or `approval_token` in MCP `mgo_action`).
- **NEVER** fabricate, reuse, widen, or bypass an approval token, and never reword an action to evade policy.

### 3. `OUTCOME_UNKNOWN` (Permanently Sealed)
- If an action returns `outcome.status == "outcome_unknown"`, the daemon permanently seals that `operation_id` because post-dispatch delivery or effect could not be confirmed.
- **NEVER auto-retry the same logical intent with a new `operation_id`** (doing so risks double-charging, duplicate transfers, or double-submission).
- Call `mgo_observe` and `mgo_audit` to inspect the real state and ask the human before taking any further mutating step.

### 4. Cross-Device Peer Control (`pairing != authorization`)
- Discover LAN `mgo` nodes via Ed25519-signed UDP beacons: `mgo peer discover --json`.
- Pair using the 120s short-lived 6-digit consent code + X25519 key agreement (`mgo peer init` -> `mgo peer confirm`, or MCP `mgo_peer_pair`).
- Confirming pairing enters **`PairedUnauth`** — **all observe, stream, audit, and control requests are rejected fail-closed** until explicit human authorization:
  ```sh
  mgo peer authorize --peer-id <peer_id> --json
  ```
- All authorized remote traffic is protected with ChaCha20-Poly1305 AEAD + HMAC-SHA256.
- Revoking a peer (`mgo peer revoke --peer-id <peer_id> --json`) takes effect in **0ms (`PEER_REVOKED`)**, immediately terminating active streams and rejecting all further requests.

### 5. Multi-Phone Concurrency Isolation
- Every device has an isolated `session_id`, forwarding port, decode pipeline, and independent `fence_epoch`.
- When driving multiple devices (e.g., multiple attached iPhones/Android/HarmonyOS devices and desktops), open and manage each device's `session_id` independently in parallel—**never serialize unrelated devices behind one global lock or shared session**.
- Human preemption (`HUMAN_CONTROL_ACTIVE`) on one phone stops AI writes only on that `session_id`; sibling sessions on other devices continue undisturbed.

### 6. Device-Level Input, Generic `app_id` & Truthful Evidence
- Always target a phone's own `device_id` (`android:...`, `ios:...`, `harmony:...`, `remote:...`) via device-level channels—**never** use host desktop pointer/keyboard coordinates to click inside a mirror window.
- `launch_app` accepts only generic validated `app_id` identifiers (zero hardcoded business-app adapters).
- `--mock` targets always report `is_mock: true`; never present mock/synthetic results as real-hardware verification.
- Never persist raw frame images or free-text user input to logs; rely on `mgo`'s redacted audit journal.
