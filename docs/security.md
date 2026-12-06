# Security and privacy

- Daemon rejects non-loopback bind addresses. No remote control is implemented. The current unauthenticated loopback surface is not a security boundary against other local processes.
- Lease/fencing validates device identity, lease ID, fence, session, expiry, and actor-scoped acquisition. Takeover, human input, pause, disconnect, and reconnect invalidate AI work and clear queued AI actions.
- Requests are parsed and validated as typed JSON before dispatch. Redaction is applied only to logged/serialized observation copies; numeric action fields are never mutated by log redaction.
- Input text and key values are redacted by default. Synthetic privacy regressions cover `InputText` and `PressKey`; no frame bytes or persistent free-text event log are implemented. Avoid sensitive-content input.
- JSON-lines requests are capped at 65,536 bytes with a bounded reader. Incomplete EOF returns `invalid_request`, oversized input returns `request_too_large`, and read timeout returns `request_timeout`; each closes the client stream. Stdio mode binds no TCP listener and keeps stdout protocol-only.
- Every action crosses the daemon lease/fencing and backend trait. Human input uses the same backend boundary and fences AI work before execution.
- Android mock mode has no ADB, scrcpy, frame, UI-tree, host-pointer, or host-keyboard path. Marker-writing fake transport commands prove mock scenarios do not invoke real transport. The separate Android probe is read-only; real input is intentionally unavailable.
- Backend execution is serialized, but takeover cannot preempt an active call unless the backend honors cooperative cancellation. No real-device takeover, latency, or production security claim is made.
