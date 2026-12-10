---
name: mgo-control
description: Control and observe any local desktop, attached phone, local mobile runtime, or paired remote MgoNode target across all 4 directions (42 links) through the unified mgo v2 CLI (--json) or stdio MCP server (mgo mcp), while strictly respecting 0ms human preemption, content-bound high-risk approvals, and OutcomeUnknown sealing.
---

# mgo v2 Control Skill

Use `mgo` to observe and control **any** discovered target—Local Desktop (Direction A), Attached Phone (Direction B), Local Mobile (Direction C), or Paired Remote Node (Direction D)—through **one unified workflow**.

## Interface Selection

1. **MCP Server (preferred for AI harnesses)**: Start `mgo mcp --daemon-url http://127.0.0.1:17320` (stdio JSON-RPC 2.0).
   - Tools (12): `mgo_devices`, `mgo_open_session`, `mgo_session_status`, `mgo_observe`, `mgo_ai_acquire`, `mgo_action`, `mgo_launch_app`, `mgo_human_takeover`, `mgo_human_release`, `mgo_peer_list`, `mgo_peer_pair`, `mgo_audit`.
2. **Scriptable CLI (`--json`)**: Every subcommand (`devices`, `sessions`, `observe`, `action`, `takeover`, `release`, `pair`, `audit`, `doctor`, `verify`) supports `--json` and returns exit code `0` on success or non-zero on error/rejected control.

## Standard Observe-First Loop

Always discover and observe before mutating any target:

1. **Discover targets**: `mgo_devices` (or `mgo devices --json`). Inspect `state == "ready"`, `target_kind`, `capabilities`, and `is_mock`.
2. **Open a session**: `mgo_open_session(device_id)` (or `mgo sessions open --device <id> --json`).
3. **Observe (read-only)**: `mgo_observe(session_id)` (or `mgo observe --session <id> --json`). Safe even while a human holds control.
4. **Acquire AI lease**: `mgo_ai_acquire(session_id, actor)` -> returns `lease_id` and monotonic `fence_epoch`.
5. **Execute fenced, idempotent action**: `mgo_action(session_id, lease_id, expected_fence_epoch, operation_id, action)` or `mgo_launch_app(session_id, app_id)`.
   - Generate one UUID `operation_id` per logical intent. Reuse the same `operation_id` only to query a cached result.
   - Check `outcome.status` (`sent`, `not_sent`, `outcome_unknown`) and `outcome.verified_effect` (`confirmed`, `unchanged`, `ambiguous`, `skipped`).
6. **Verify audit coverage**: `mgo_audit(session_id)` (or `mgo audit --session <id> --json`).

## Mandatory Safety Rules (Fail-Closed)

### 1. `HUMAN_CONTROL_ACTIVE` (0ms Human Preemption)
- Any human takeover or pointer/key input immediately preempts AI control and bumps `fence_epoch` (locally and across paired remote nodes).
- When you receive `HUMAN_CONTROL_ACTIVE` or `STALE_FENCE`:
  - **Stop mutating immediately.**
  - **NEVER** call `mgo_human_release` on your own unless the human explicitly instructs you to resume.
  - Read-only `mgo_observe` and `mgo_session_status` remain safe while waiting.

### 2. `APPROVAL_REQUIRED` (Content-Bound High-Risk Gate)
- High-risk apps/payloads (payments, transfers, account deletion, system settings, destructive shell commands) fail closed with `APPROVAL_REQUIRED` and the expected SHA-256 digest of `(app_id, action_kind, payload)`.
- Present the exact action and target to the human for confirmation. Never bypass, reword to evade policy, or fabricate an `ApprovalToken`.

### 3. `OUTCOME_UNKNOWN` (Permanently Sealed)
- When an action returns `outcome.status == "outcome_unknown"`, the `operation_id` is permanently sealed by the daemon because delivery/effect could not be confirmed after dispatch.
- **NEVER retry the same intent with a new `operation_id`** (doing so risks double-charging or double-submitting).
- Call `mgo_observe` and `mgo_audit` to verify actual device state and ask the human before taking any further mutating step.

### 4. Cross-Device Peer Control (`pairing != authorization`)
- Pairing a remote `MgoNode` (`mgo_peer_pair` `init` -> `confirm`) only establishes `paired_unauth` (observe-only).
- Remote control requires explicit authorization (`mgo_peer_pair` `authorize`) and terminates immediately upon `revoke` (`PEER_REVOKED`).

### 5. Truthful Evidence
- `--mock` targets always report `is_mock: true`. Never present mock output as real-device hardware verification.
- Never use host desktop pointer/keyboard APIs to control an attached phone; always target the phone's `device_id`.
