# Browser to same-session phone bridge evidence (2026-12-08)

## Scope

This change adds the minimum browser bridge for the existing macOS authenticated USB phone lane. The loopback HTTP listener is optional and is created by the same `launch_mac::phone::serve` process that owns the inherited authenticated Unix stdio session, `SessionRuntime`, `Adapter`, frame provider and clock.

The legacy controller HTTP path remains unchanged for mock/desktop callers. Windows, iOS, HarmonyOS and platform-independent backend surfaces are not changed by this bridge.

## Exact route and authorization boundary

- `POST /api/rpc` is still validated by the existing HTTP host, origin, JSON media-type and body limits before bridge dispatch.
- `bridge_open` is handled only by the daemon-owned bridge. It requires the currently open runtime session's exact `device_id` and `session_id`. The response mints an opaque `bridge_token` and returns the server-bound device/session/claim/fence, stream/subscription, operation and idempotency projection. The browser cannot choose the claim, fence, grant, operation or idempotency values.
- `frame_next` requires that bridge token and exact binding. The bridge rechecks the live runtime session and exact device/session/claim/claim epoch/fence epoch before delegating to the existing `launch_mac::phone_private` frame route. The private route checks the provider key and returns one in-memory `FrameDelivery` with shared `FrameSubscriptionKey`, `FrameDeliveryToken`, `FrameMetadata` and transient base64 PNG pixels. Bytes are not logged, audited or persisted.
- `frame_input` requires the same binding plus the server-issued operation and idempotency fields. The private route rechecks the exact frame sequence, credit generation and transform generation before looking up the daemon-owned active human grant and calling the existing `SessionRuntime::submit_human`. Missing or changed grant is refused before adapter input.
- The browser-side console now opens the bridge only for a backend that advertises the daemon-owned `bridge` marker. It forwards frame-bound input through the installed sink and keeps the existing device/session/frame gates. It does not send legacy `take_over` or `human_input` and does not mint authority values.
- HTTP loopback and same-origin checks authenticate the browser caller at the listener boundary. The daemon session, claim, fence and grant checks remain authoritative. The bridge has no independent claim, lease, fence, audit or idempotency authority.

## Tests

Host: Darwin 24.6.0 arm64. Rust toolchain: rustc 1.98.0 (88d9e12ae), cargo 1.98.0 (797e8a9bc). No real device, ADB installation, screen capture, input injection, account or network service was used.

- `node --test apps/mgo-desktop/console.test.mjs` passed **11/11**.
- `CARGO_NET_OFFLINE=true CARGO_BUILD_JOBS=2 cargo test --offline --locked -p mgo-daemon --bin mgo-daemon launch_mac::tests::wire::browser_http_bridge_reuses_authorized_session_and_rejects_unbound_input -- --exact --test-threads=1` passed **1/1** over a real loopback HTTP socket and inherited Unix session. It covered successful `frame_next`, server binding, stale binding refusal, old-frame generation refusal, `frame_input` refusal without a grant and zero fake-ADB input/launch writes.
- `CARGO_NET_OFFLINE=true CARGO_BUILD_JOBS=2 cargo test --offline --locked -p mgo-daemon --bin mgo-daemon launch_mac::tests::wire::fake_adb_launch_through_phone_api -- --exact --test-threads=1` passed **1/1** with the existing 27 fake-ADB authority cases.
- `CARGO_NET_OFFLINE=true CARGO_BUILD_JOBS=2 cargo test --offline --locked -p mgo-daemon --lib phone_api -- --test-threads=1` passed **23/23**, including takeover fencing and AI refusal after a verified human grant in the existing in-memory runtime tests.
- `CARGO_NET_OFFLINE=true CARGO_BUILD_JOBS=2 cargo test --offline --locked -p mgo-daemon --test http_console -- --test-threads=1` passed **5/5**.
- `cargo fmt --all` and targeted `git diff --check` passed.

The requested heavy `just check` gate was not started because the current session instruction reserves it as a single slot.
