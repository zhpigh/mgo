# Security and privacy

- Daemon rejects non-loopback bind addresses. No remote control is implemented.
- Lease/fencing validates every submitted action; takeover increments fencing generation and clears queued AI actions.
- Default action logs omit input text. Protocol redaction test covers synthetic credentials; raw requests are redacted before dispatch.
- No frame capture or persistent event log is implemented. Avoid sensitive-content input.
- JSON-lines request cap is 64 KiB. EOF terminates client session.
- Android backend detection is read-only; real input is intentionally unavailable.
- Current implementation uses unauthenticated loopback and must not be treated as a security boundary against local processes. No production deployment.
- Mock executor and daemon are prototypes: blocking backend execution is serialized but takeover cannot preempt an active call unless backend honors `cancel`; no claim of real-device takeover.
