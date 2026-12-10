# Security Policy

## Supported Versions

`mgo` is currently in active v2 pre-release development (`2.0.0-alpha.1` on `master`). Security fixes are applied to `master` and included in the next pre-release / release tag.

| Version / Branch | Supported |
|---|---|
| `master` (`2.0.0-alpha.1`) | Yes |
| `v1-phase1-archive` | No (archived) |

---

## Security Architecture & Non-Negotiable Invariants

`mgo` is designed as a fail-closed, local-first control plane shared between humans and AI Harnesses. Security boundaries are enforced in `mgo-core` and `mgo-daemon`, not left to clients.

### 1. Loopback-Only Control Plane by Default
- `mgo-daemon` binds exclusively to loopback (`127.0.0.1:17320` by default) for REST v2, mirror WebSockets, and the embedded fallback Mirror UI.
- Cross-device peer transport is **off by default** and only listens when explicitly enabled via `--peer-bind`. Local-only management routes (such as local session creation, approval issuance, and local peer-audit proxy routes) are never exposed on `--peer-bind`.
- On-device mobile runners (such as the clean-room MIT `ios-runner` XCUITest server on `127.0.0.1:8187` and Direction C mobile-self bridges) bind strictly to device loopback.

### 2. `pairing != authorization` & Authenticated Peer Mesh
- **LAN Discovery**: UDP discovery beacons (`239.255.173.20:17321`) are signed with each node's **Ed25519** identity key and verified before surfacing any peer.
- **Mutual-Consent Pairing**: Pairing uses a short-TTL (120s) **6-digit verification code** paired with **X25519** key exchange.
- **Zero Implicit Privilege**: Completing pairing places a peer in `PairedUnauth`, which grants **zero** observation, live-mirror, audit, or remote-control permission (`HTTP 403 PEER_NOT_AUTHORIZED`). Explicit authorization scopes (`observe` / `control`) must be granted separately by the target node owner.
- **Mandatory AEAD + HMAC**: All authorized cross-device requests and live mirror WebSocket streams require **ChaCha20-Poly1305 AEAD** confidentiality/integrity protection and **HMAC-SHA256** request authentication.
- **0ms Revocation**: Revoking a peer (`PEER_REVOKED`) immediately tears down active AEAD mirror streams and rejects all subsequent remote observe, control, and audit requests.

### 3. 0ms Human Preemption & Monotonic Fencing
- Every AI and remote action must hold an active daemon lease and present the current monotonic `fence_epoch`.
- Any human takeover or direct human pointer, touch, scroll, or keyboard input immediately transitions the target device session to `Human`, bumps `fence_epoch`, and causes in-flight or subsequent AI/remote writes to fail closed with `HTTP 409 HUMAN_CONTROL_ACTIVE` in 0ms.
- Multi-device isolation ensures human preemption on one device never disrupts unrelated devices, while strictly gating all sessions targeting the preempted device.

### 4. Server-Signed Single-Use High-Risk Approval Tokens
- High-risk operations (payments, transfers, account deletion, security/system settings, etc.) fail closed with `APPROVAL_REQUIRED` by default.
- Execution requires a single-use, short-TTL (default `60s`, hard cap `300s`) `ApprovalToken` minted by `mgo-daemon` and signed with **HMAC-SHA256** using the daemon's ephemeral secret key.
- Tokens are cryptographically bound to `(device_id, app_id, action_kind, payload_digest, nonce, expires_at_ms)` and verified in constant time; forged, expired, replayed, or parameter-mismatched tokens are rejected fail-closed.

### 5. Three-State Idempotency & Permanent `OutcomeUnknown` Sealing
- Action outcomes strictly converge to `Sent`, `NotSent`, or `OutcomeUnknown`.
- Replaying an already-completed `operation_id` returns the cached verdict without re-executing the side effect.
- Once an action enters `OutcomeUnknown` (for example, transport drop after dispatch), `mgo-daemon` **permanently seals** that `operation_id` so neither AI retries nor clients can trigger duplicate payments or state mutations.

### 6. Symlink, Path-Containment, Injection & Privacy Protections
- **Symlink & Path Containment**: File-backed platform captures (such as the Linux Wayland `xdg-desktop-portal` screenshot reader) reject symlinks via `symlink_metadata`, verify canonical containment within approved roots (blocking `/etc/passwd` and parent-directory symlink escapes), and check file identity across open to defend against TOCTOU symlink swaps.
- **Input & App-ID Validation**: `validate_app_id` rejects `..` path traversal, path separators, whitespace, and shell metacharacters across all `LaunchApp` paths; `hdc` / `adb` / `uitest` command wrappers reject injection payloads fail-closed.
- **Fail-Closed Release Verification**: `scripts/install.sh` and `scripts/install.ps1` require matching `SHA256SUMS.txt` checksums for downloaded release archives and abort if checksums are missing or mismatched.
- **Redacted Audit Trail**: Structured JSONL audit logs record monotonic sequence numbers and gap detection (`coverage_complete`), and **never persist raw frame pixels, screenshots, or free-text user input**.

---

## Out of Scope

The following are explicitly outside `mgo`'s threat model:
- A compromised local user account on the same host (any process running as the same local OS user can already access local loopback sockets and OS accessibility/input APIs).
- Physical access to an unlocked device or host machine.
- Intentional OS-level sandbox or lock-screen restrictions (for example, iOS App Sandbox forbidding hostless cross-app control without Developer Mode XCUITest, iOS Local Network Privacy prompts, Windows Secure Desktop / UAC prompts, or a locked macOS console). `mgo` is designed to respect these OS boundaries and fail closed rather than bypass them.
- Synthetic `--mock` mode, which is intended strictly for testing and CI.

---

## Reporting a Vulnerability

**Please do not report security vulnerabilities in public GitHub issues or pull requests.**

To report a security issue responsibly:
1. Use GitHub's **Private Vulnerability Reporting** (Security Advisories) on [`zhpigh/mgo`](https://github.com/zhpigh/mgo/security/advisories/new).
2. Include:
   - Affected component(s) and commit SHA or release version
   - OS / device environment and whether `--peer-bind` or `--mock` was enabled
   - Minimal reproduction steps or proof-of-concept
   - Expected fail-closed behavior vs. observed behavior and security impact
   - Please redact any personal screenshots, device identifiers, tokens, or private app data from your report.

We aim to acknowledge reports within **72 hours**, provide an initial triage assessment within **7 days**, and coordinate a fix and advisory disclosure timeline with the reporter before public release.
