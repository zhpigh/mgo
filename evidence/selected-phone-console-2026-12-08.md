# Selected-session phone console — 2026-12-08

**Result:** The browser console requires a selected online daemon target and now contains a real frame consumer: it paints consecutive frames, drops frames that belong to another device or session or that are older in sequence, credit generation or transform generation, clears the surface on disconnect or device change, and maps a tap on the displayed frame to device coordinates with the server transform. Human input on a frame requires a server-installed input sink; the console does not claim to be the human. **No named phone, no real frame stream and no real input were exercised.** This is not a production mirror and not L2 evidence.

## What is connected

- Product entry: the daemon embeds `apps/mgo-desktop/index.html` and serves its exact bytes at `/` (`crates/mgo-daemon/src/http.rs:10,269–312`). The console uses the same-origin `/api/rpc` `list_devices` and selected `get_status`, not `/api/status` (hardwired to `local`). Today the actual list contains just the logical `local` target, **not** a list of attached phones (`crates/mgo-protocol/src/lib.rs:127–147`). The Tauri/Slint comparison uses an in-memory mock and placeholder (`experiments/desktop-stack/crates/mgo-desktop-core/src/lib.rs`); it is not the daemon console.
- Each selection pins the target ID, exact controller session and backend identity. IDs from `Controller::new` are Unix nanoseconds, not safe JavaScript integers. The console uses JSON integer source tokens and, for AI lease requests, `JSON.rawJSON`; browsers without exact integer support fail closed on unsafe IDs rather than silently rounding. A later poll cannot choose a replacement session. Stale replies are ignored, and removal, offline status, failed transport or session mismatch clears readouts, drafts, controls and the frame surface. Changes already dispatched cannot be undone by the browser.
- AI actions still use the mock backend's `execute` with this page's current lease, fence and exact session.

## Frame consumer (this round)

- Intake is the server's `FrameReady` projection: `key{device_id, session_id, stream_id, subscription_id}`, `token{sequence, credit_generation}`, `metadata.display_transform{generation, rotation, device_width, device_height, viewport_width, viewport_height, offset_x, offset_y}`. Pixel bytes are handed over as an in-memory bitmap only; the console never stores, logs or audits them.
- Gating: a frame is painted only when its `device_id` and exact `session_id` equal the current selection, and when it is not older than the frame on screen in `sequence`, `credit_generation` and transform `generation`. Another stream or subscription is rejected. Rejected frames are counted, and the previous frame stays on screen.
- Clearing: the surface is emptied when the selection changes, when the session or device is replaced, when the target goes offline or disappears, and when the provider closes the stream. A frame offered for a device that is not selected is never painted.
- Mapping, driven by the server transform: the image is fitted into the element box (browser-level letterbox), converted to viewport units, the viewport offset is subtracted (viewport-level black bars), the presentation rotation is undone, and the result is rejected if it falls outside the device surface. The browser never derives coordinates from host or window geometry. The console's reading of the transform is stated in the code; the shared owner owns the authoritative semantics.
- Frame-bound request: a tap produces `{device_id, session_id, stream_id, subscription_id, frame_sequence, credit_generation, transform_generation, action{tap{x,y}}}`. It names the frame it was aimed at so the server can reject a request that outlived that frame.

## Human input is deliberately not connected

- The legacy `/api/rpc` `take_over` and `human_input` controls are **unwired and permanently disabled**. Those requests take a logical target but no session precondition and no broker credential (`crates/mgo-protocol/src/lib.rs:28–48`), so a status preflight could not atomically fence a later human mutation. Leaving them live would show an unconnected path as available and would let the browser act as "the human".
- The console's frame tap needs a server-installed input sink (`mgoConsole.setInputSink`) for the selected session. The sink is the trust gate and no capability string is invented in the console. The browser generates no grant, claim, credential or epoch. The shared contract is: the same-session authority issues a runtime grant via `human_takeover`, then `submit_human(operation_id, idempotency_key, grant_id, device_id, session_id, claim_id, claim_epoch, expected_fence_epoch, action)` re-checks claim/session/fence/grant atomically before dispatch (`crates/mgo-daemon/src/phone_api/dto.rs:42,295–305,788–803`).
- The current macOS USB adapter refuses `dispatch_human`, so these are interface boundaries, not a working human-input path.

## What the frame consumer does not have

- Actual Android capture code: after explicit connection `AdbTransport` records the selected serial; `capture_frame` executes targeted `exec-out screencap -p`, bounds the bytes and returns a PNG (`crates/mgo-backend-android/src/transport.rs:245–300`; `crates/mgo-backend-android/src/adb.rs:184`). `AndroidFrame` carries sequence, dimensions, encoding, time and bytes, not the daemon target/session (`crates/mgo-backend-android/src/device.rs:85`). The separate observation contract has device/session/stream/subscription IDs and generation/credit checks (`crates/mgo-core/src/phase1/observation.rs:19`; `crates/mgo-observation/src/frame.rs:69`); its queue accepts metadata/tokens, not display pixels. **No frame route reaches this page**: the daemon's HTTP surface serves only `/`, `/api/status`, `/api/backend` and `/api/rpc` (`crates/mgo-daemon/src/http.rs:269–312`), and `/api/rpc` has no frame operation. `screen_stream` in backend capabilities is not a delivered subscription. No fixture image, frame cache, screenshot fallback or `<img>`/`<video>` element is installed.

## Host × phone boundary (source review; not hardware support)

| Direction | Existing path in this tree | Official platform boundary / missing product path |
|---|---|---|
| macOS → Android | Browser reads daemon metadata; synthetic controls use mock backend. Public Android SDK Platform-Tools ADB discovery, selected-serial capture and device-level input implementations exist separately. | USB debugging plus device-side authorization (or authorized wireless debugging/pairing) is required. A startup discovery result is not an active capture or input session. No session-bound frame or real takeover in the browser. |
| macOS → iPhone | Separate usbmux/lockdown + WDA test adapter; no daemon-console iPhone provider. Repository evidence distinguishes discovery from WDA input. | Apple's iPhone Mirroring is an Apple-managed human feature on eligible devices/accounts, not a general third-party API for this daemon. Public capture is app/consent scoped; XCTest/WDA needs an appropriate test runner/session. No public general arbitrary-app injection grant, capture feed or console integration here. |
| Windows → Android | Same portable ADB model in source; no Windows phone provider or named-host/phone result established here. | Requires authorized SDK Platform-Tools/device connection (and appropriate USB driver when required). Microsoft's Phone Link phone-screen/apps features depend on supported devices; that app does not establish an mgo target/session or grant. No `SendInput` into a mirror window. |
| Windows → iPhone | No Windows-to-iPhone mirror integration. Platform-neutral iOS adapter/test code is not evidence of Windows usbmux discovery or WDA delivery. | Phone Link's supported iPhone communication/notification features do not provide a general phone-screen/input API to mgo. Apple's iPhone Mirroring is a Mac feature. No host-input workaround. |

Prior iOS implementation and limits: `crates/mgo-backend-ios/src/public_boundary.rs:23–35`, `crates/mgo-backend-ios/src/native.rs:204–246`, `evidence/phase1-ios-transport-2026-12-06.md`. Platform summaries describe product/API boundaries, not an externally rechecked eligibility list; no network lookup this run.

## Reproduce / interpret

Base: `git rev-parse HEAD` → `fbc04c77088912141470e498a9bab72b9f06b0b1`, plus uncommitted console and test. Darwin 24.6.0; Node v26.5.0; Git 2.50.1 (Apple Git-155).

| Command from worktree root | Observed |
|---|---|
| `node --test apps/mgo-desktop/console.test.mjs` | 11 passed, 0 failed/skipped. Executes the embedded product script in Node with a synthetic DOM, bitmap and RPC stub; no sockets, windows, browser or executable daemon. |
| `git diff --check -- apps/mgo-desktop` | Exit 0; tracked console diff has no whitespace errors. |
| `shasum -a 256 apps/mgo-desktop/index.html apps/mgo-desktop/console.test.mjs` | Run after this round; hashes are not capability evidence. |

Reviewable acceptance: before selection no writes and no target readout; A and B return distinct counters and adjacent u64 session IDs beyond 2^53. The legacy human and takeover controls have no listener and never write. A new frame replaces the visible frame; a repeated, lower, other-device, other-session or older-generation frame is rejected and the shown frame is unchanged; changing selection empties the surface. A tap on the frame maps through scale, viewport black bars and rotation to device coordinates, is bound to the frame sequence and transform generation, and a click in the browser letterbox never reaches the sink. A delayed A response cannot paint over B or redirect a pending input. Replacing, removing or disconnecting the session clears the view without auto-rebinding. A non-mock target advertising touch and capture has zero writes and no image.

These checks cover **the frame consumer's gating, clearing, mapping and request shaping**, not pixels from a device, hardware input, browser layout, real permission loss, or end-to-end mirror latency.

Per light-check-only scope, skipped `just check`, Rust builds, real HTTP server/browser, dependency installation, device/permission probes, window automation, network, commits and release.

## Remaining product wiring

1. A daemon route that delivers `FrameReady` metadata plus pixels to the console, bound to the selected device and session, with a close event on disconnect or device change.
2. A server-installed input sink that turns the frame-bound request into `submit_human` after the same-session authority issues a runtime grant, so the server performs the atomic claim/session/fence/grant re-check. The current macOS USB adapter refuses `dispatch_human`, so this path needs a backend that accepts it before any real-device human interaction is testable.
3. A named-device test plan covering frame replacement under load, permission loss and teardown, and safe device-level human interaction, with explicit device approval. Until then, no L2 claim.
