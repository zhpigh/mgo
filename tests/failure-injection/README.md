# Failure injection

Run `just check`. Current deterministic failure coverage lives in Rust tests:

- expired lease rejected before backend execution
- human takeover clears queued actions and fences later requests
- disconnect/restart invalidates old leases
- oversized/invalid JSON request rejected
- synthetic input text redacted

The loopback integration smoke starts the real mock daemon and verifies takeover/late-action rejection. Backend timeout cancellation and process-restart injection remain plausible risks, not verified device behavior.
