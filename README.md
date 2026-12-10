# mgo v2 — Lean Unified Multi-Device Control & Live Mirror

`mgo` v2 unifies all 4 control directions (A: Desktop→Self, B: Desktop→Phone, C: Phone→Self, D: Cross-Device Peer Mesh) across all 6 platforms (`macOS`, `Windows`, `Linux`, `Android`, `iOS`, `HarmonyOS` — 42 links) under **one `MgoNode` + `ControlBackend` model** in **4 lean Rust crates**.

## Architecture (4 Crates)

| Crate | Responsibility |
|---|---|
| `crates/mgo-core` | Single source of truth: domain DTOs, preemptive session state machine (0ms human preemption + monotonic `fence_epoch`), `operation_id` idempotency & `OutcomeUnknown` sealing, content-bound SHA-256 high-risk approval gate, 4-layer RGBA effect verifier (status-bar allowlist + connected cluster detection), redacted JSONL audit journal with gap accounting, `PeerRegistry` (`pairing != authorization`, HMAC-SHA256 + ChaCha20-Poly1305 AEAD), and unified `ControlBackend` / `CompositeBackend` trait. |
| `crates/mgo-backends` | All 6 platform backends (`android` via Apache-2.0 `scrcpy-server 5.0.1` + `adb`, `ios` via read-only `xcdevice` fail-closed, `harmonyos` via `hdc`, `macos` via read-only TCC + CoreGraphics, `windows` via Win32 `SendInput`, `linux` via X11/Wayland fail-closed), `mobile_self` (Direction C contract), `remote_peer` (Direction D / 36 cross-device pairs), and explicit `--mock` backend. |
| `crates/mgo-daemon` | Loopback-only (`127.0.0.1:17320`) `tokio` + `axum` daemon serving REST v2, authenticated peer pairing/remote-control routes, live mirror WebSocket (H.264 / PNG + 0ms human preemption), and embedded `apps/mirror-ui/index.html` (WebCodecs H.264 `<canvas>` + PNG fallback). |
| `crates/mgo-cli` | Single `mgo` binary: `daemon`, `doctor`, `verify`, `devices`, `sessions`, `observe`, `action`, `takeover`, `release`, `audit`, `pair`, and `mcp` (12-tool stdio JSON-RPC 2.0 MCP server); every subcommand supports `--json`. |

## First-Class AI Harness Surfaces (All 4 Directions / 42 Links)

Regardless of target (`LocalDesktop`, `AttachedPhone`, `LocalMobile`, `PairedRemote`), AI harnesses drive control through three uniform interfaces:

1. **MCP Server (`mgo mcp`)**: 12 stdio JSON-RPC 2.0 tools (`mgo_devices`, `mgo_open_session`, `mgo_session_status`, `mgo_observe`, `mgo_ai_acquire`, `mgo_action`, `mgo_launch_app`, `mgo_human_takeover`, `mgo_human_release`, `mgo_peer_list`, `mgo_peer_pair`, `mgo_audit`).
2. **Agent Skill**: [skills/mgo-control/SKILL.md](skills/mgo-control/SKILL.md) (drop-in skill for Claude Code, Codex, Antigravity, OpenClaw, etc.).
3. **Scriptable CLI (`--json`) & Custom Scripts**: [examples/scripts/drive-target.sh](examples/scripts/drive-target.sh), [examples/scripts/mcp-smoke.py](examples/scripts/mcp-smoke.py), and [examples/scripts/mcp-smoke.mjs](examples/scripts/mcp-smoke.mjs).

## Core Safety Invariants

1. **0ms Human Preemption**: Any human takeover or pointer/key input (REST or WebSocket) immediately transitions control to `Human`, bumps `fence_epoch`, invalidates any active AI lease, and blocks subsequent AI or remote peer actions with `HUMAN_CONTROL_ACTIVE`.
2. **Three-State Action Contract & Sealing**: Actions return `Sent { verified_effect, evidence } | NotSent { code, reason } | OutcomeUnknown { reason }`. Duplicate `operation_id` returns the cached outcome without re-execution; `OutcomeUnknown` is permanently sealed.
3. **Content-Bound High-Risk Approval**: Sensitive actions/apps/payloads fail closed with `APPROVAL_REQUIRED` unless paired with an `ApprovalToken` matching the exact SHA-256 digest of `(app_id, action_kind, payload)`.
4. **Trust Separation (`pairing != authorization`)**: Confirming a peer pairing creates a `PairedUnauth` peer; remote control requires explicit authorization and is immediately terminated upon revocation (`PEER_REVOKED`).
5. **Truthful Evidence**: `--mock` is always explicit and reports `is_mock: true`. Real-device status is tracked honestly in [docs/phase1-matrix.md](docs/phase1-matrix.md) (`0/42` until named-device tests run).

## Quickstart

```sh
# 1. Inspect local host capabilities (adb, scrcpy-server, ffmpeg, hdc, TCC, daemon)
cargo run -p mgo-cli -- doctor --json

# 2. Run self-contained end-to-end verification (8 checks: B1 invariants + Desktop A + Dual-Daemon Peer D)
cargo run -p mgo-cli -- verify --mock --json

# 3. Start loopback daemon with live Mirror UI at http://127.0.0.1:17320/
cargo run -p mgo-cli -- daemon --mock

# 4. Run full quality gate
just check
```
