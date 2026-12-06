# Product scope

mgo aims to let a human and AI share a phone session through a local daemon. Device input must be injected at device level; AI must never steer the host pointer, type into a mirror window, or use desktop coordinates. The browser console is an observation and human-input surface only; in Phase 1 the daemon serves it over loopback HTTP as the human's interface, alongside the loopback JSON-lines and stdio transports.

Phase 1 delivers the mock-only vertical slice: a lease/fencing daemon with loopback JSON-lines, stdio and browser-console HTTP transports, a daemon-backed CLI, an MCP stdio server, the loopback browser console, the Android mock contract backend, and a read-only Android tool/device probe. Every transport is loopback-only and mock-only, and the phone API bridge is a daemon-local library surface that installs no transport of its own. It does not deliver real Android input, frame streaming, UI tree, production mirror, or verified takeover latency. No external real-account/message/data-changing action is in scope.

Human/AI/Idle, paused, and offline states are visible in the console. Human input uses the daemon/backend boundary and invalidates AI leases. Every surface is visibly marked mock-only. iPhone and HarmonyOS remain experimental/unverified.
