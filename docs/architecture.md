# Architecture

```text
Browser console / daemon-backed CLI / MCP stdio server
                         │ loopback HTTP, TCP JSON-lines, or stdio
                  Phone Control Daemon
             device + actor identity, lease/fencing, queue
                         │ serialized backend trait
     Android mock contract (default) / ADB backend (selectable, unverified)
```

mgo has two deployment directions that share this daemon and its authority runtime. The diagram above is **phone control**: the phone is the device, and the ADB backend (when selected) is the real phone transport. The separate **desktop direction** targets the computer's own applications instead; it is described under "Desktop direction (Direction A)" below and does not replace or weaken the phone direction.

The daemon owns one synthetic device, `local`. The JSON-lines TCP transport, the browser-console HTTP surface and every other listener bind only to numeric loopback addresses. `--stdio` serves newline-delimited JSON on stdin/stdout without binding TCP; stdout contains protocol responses only and diagnostics go to stderr. The browser console is one prototype human observation/input/RPC surface over HTTP, **not MCP** and not a product requirement: the human mirror/input surface is UI-agnostic, and every such surface must share the daemon's session and route human input through the daemon's authority path. The phone API bridge (`crates/mgo-daemon/src/phone_api`) is transport-free; the daemon's `--backend phone` mode binds a separate loopback-only listener (`crates/mgo-daemon/src/phone_api_server.rs`, `--phone-api`, default `127.0.0.1:8791`) that serves its eight closed routes through one deterministic, device-free `SessionRuntime`. The five WP1 tools have no endpoint and fail closed with `unsupported_capability` and `no WP1 endpoint is served`.

## Protocol and ownership

Requests are typed JSON before any logging or redaction. Lease acquisition requires `device_id` and a non-empty `actor_id`; lease reuse is actor-scoped. Release and execution also carry `device_id`, `lease_id`, `fence`, and `session_id`. Lease IDs and fencing tokens are independent values. Unknown devices, stale sessions, expired leases, wrong fences, and actor mismatches fail closed.

Actions use the normalized envelope `{"action":"tap","params":{"x":10,"y":20}}`; swipe uses `{"action":"swipe","params":{"x1":0,"y1":0,"x2":1,"y2":1}}`, and text uses `{"action":"input_text","params":{"text":"..."}}`. For phone control, coordinates are synthetic device coordinates, never desktop coordinates. The separate desktop deployment direction described below deliberately targets the computer's own applications instead.

Execution validates and admits work before backend dispatch. `drain_one` returns an explicit `NotQueued` or `Executed { lease_valid }` outcome. If takeover, pause, expiry, disconnect, or reconnect happens during a backend call, the response reports the side effect and `executed_but_lease_invalidated` separately instead of retroactively claiming rejection. A dequeue that finds no queued action returns `action_not_queued`, never a false execution claim.

The action timeout is one end-to-end deadline that starts before serialized-executor acquisition. Executor wait is bounded by that deadline; if it expires while queued, the matching request is removed without dispatch and returns `action_deadline_exceeded` with `executed: false`. Once dispatched, the backend receives only the remaining budget, and `backend_timeout` means dispatch occurred but completion did not finish within that budget.

Human input crosses the same backend trait as AI input. It fences AI work and clears the AI queue before waiting for the serialized executor. Backend cancellation is cooperative; a backend that ignores its contract cannot be preempted.

## Transport boundaries

- Daemon JSON-lines (TCP)/stdio: JSON-lines, 65,536-byte request limit, explicit `invalid_request`, `request_too_large`, and `request_timeout` responses. EOF, timeout, and oversized input close the client stream; daemon termination closes the listener.
- CLI: every command uses `mgo-client` to connect to the running daemon. Its transport deadline is `max(3s, action_timeout) + 5s`, beyond the daemon's end-to-end action deadline. Text is read from stdin with a bounded line reader and is not echoed.
- MCP: `mgo-mcp` implements MCP JSON-RPC 2.0 over stdio, protocol version `2024-11-05`, with `initialize`, `tools/list`, and `tools/call`. It is a client of the daemon, not an alternate control path.
- HTTP: serves the prototype browser console — one human observation/input surface — and the loopback status/RPC endpoints. It binds only to a numeric loopback address, is mock-only, has bounded headers/body, enforces loopback `Host`/`Origin` checks, and serves no frame stream. The `--backend phone` phone API listener is a separate loopback-only JSON-lines surface for the eight closed phone routes; it also installs no caller authentication and no persistent store.
- Peer transport (`mgo-peer`): a real TCP socket transport that binds `127.0.0.1:0` only and moves length-prefixed sealed frames. Loopback, same-host USB (loopback-backed), and an exactly listed trusted-LAN interface/trust pair are accepted; public Internet, relay, cloud-broker, arbitrary-tunnel and unknown bindings are refused with `UnsupportedBinding` before a socket is opened. A malformed, oversized, or truncated frame is an error, never a partial frame; a clean EOF at a frame boundary is `Ok(None)`. The production channel uses ChaCha20-Poly1305 with a fresh 96-bit nonce per frame. This is deterministically tested, including a real loopback round trip, but it has not been exercised against a named physical device or an off-host trusted LAN, and it implements no key agreement.

The Android mock contract reports deterministic action counters and failure injection. It has no ADB, scrcpy, frame, UI-tree, host-pointer, or host-keyboard path. The separate Android probe is read-only and advertises no input capability. The daemon's default backend remains this mock.

`mgo-daemon --backend android` selects a **different, compiled** backend: `AdbAndroidBackend` over `AdbTransport`. It is implemented against public ADB behavior but is **unverified against any real device**. It enumerates devices read-only at startup, derives `real_device` from the transport's actual connection state (never a hardcoded claim), and fails closed with an explicit reason when adb is unavailable, no device is attached, or the attached device is unauthorized/pairing-required. It never falls back to the mock. The wire contract (frozen) exposes the backend name, transport, `mock`, `real_device` and `online` in status; the device-presence/pairing detail is reported on the daemon's startup diagnostics because the status struct carries no device-list field.

## Desktop direction (Direction A)

The phone rule in this document — AI must never steer the host pointer, type into a
mirror window, or use desktop coordinates — is scoped to **phone control**. It
forbids using the host desktop as a proxy for a phone session. The desktop
deployment direction is the opposite product goal: the computer's own
applications are the target, so injecting a real desktop event is correct.

`crates/mgo-backend-macos` implements that direction behind the same shared
`DesktopInputAdapter` seam and the same authority runtime. The native port:

- resolves the live main display from `CGMainDisplayID`, `CGDisplayBounds` and
  `CGDisplayPixelsWide/High`; only the main display is targeted and a coordinate
  outside its pixel bounds is refused with `InvalidInput`, never clamped;
- interprets device coordinates as main-display physical pixels and converts
  them to global CoreGraphics points at the pixel centre;
- probes TCC read-only with `AXIsProcessTrusted`, `IOHIDCheckAccess` and
  `CGPreflightScreenCaptureAccess`. It never prompts, requests, resets or
  modifies a permission. When the public API cannot distinguish "refused" from
  "never asked", it reports `NotDetermined` rather than guessing;
- fails closed before any event when a declared gate (Accessibility + Input
  Monitoring for input) is not `Granted`;
- injects pointer down/drag/up, Unicode text and named keys with public
  `CGEvent` calls. `cancel_and_confirm` releases a held button or key and says
  honestly when nothing was held;
- rejects oversized text, empty text/key payloads and unknown key names with
  `InvalidInput` before an event exists, and reports any post-dispatch injector
  failure as `TransportFailure` so the authority runtime can move to
  `BackendUncertain` rather than claim a no-effect outcome.

The real implementation is `#[cfg(target_os = "macos")]`. On every other
target the same public shape compiles and fails closed with `Unsupported`
(the API family is absent there; `PlatformBlocked` would falsely imply the
platform exists and forbids the operation). CI on Linux therefore still builds
and tests the crate.

What has actually been observed on a named host (owner's macOS 15.8.1 /
Darwin 24.6.0 / aarch64 Mac, recorded in `evidence/phase1-macos-native-
transport.md`): read-only permission probing, live main-display geometry, and
real injections confined to a scratch AppKit surface this project owns — a
pointer tap, a Unicode text payload and a Return key press. That is
host-scoped behaviour evidence, not recurring device CI, released support, or
a claim that arbitrary third-party applications are controlled reliably.
