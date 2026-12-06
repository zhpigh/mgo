# Product scope

mgo aims to let a human and AI share a phone session through a local daemon. Device input must be injected at device level; AI must never steer the host pointer, type into a mirror window, or use desktop coordinates. The browser console is an observation and human-input surface only.

Phase 0 delivers a mock-only vertical slice: a lease/fencing daemon, daemon-backed CLI, MCP stdio server, loopback browser console, Android mock contract backend, and read-only Android tool/device probe. It does not deliver real Android input, frame streaming, UI tree, production mirror, or verified takeover latency. No external real-account/message/data-changing action is in scope.

Human/AI/Idle, paused, and offline states are visible in the console. Human input uses the daemon/backend boundary and invalidates AI leases. Every surface is visibly marked mock-only. iPhone and HarmonyOS remain experimental/unverified.
