# B1 physical preflight — daemon-to-sink wiring blocker — 2026-12-08

## Result

**Unknown / not run.** The rerun stopped before Android screen capture, frame-bound input, AI device action, human takeover, or post-takeover AI rejection. The integrated page contains the offline frame consumer, but the runnable daemon has no browser-to-USB-session bridge for the private B1 frame lane. No direct ADB, scrcpy, mirror window, host pointer, or host keyboard workaround was used.

## Exact identity

- Git HEAD: `fbc04c77088912141470e498a9bab72b9f06b0b1`.
- Dirty crate-source fingerprint command:
  `{ git diff --name-only; git ls-files --others --exclude-standard; } | LC_ALL=C sort -u | grep '^crates/' | xargs shasum -a 256 | shasum -a 256`
- Dirty crate-source fingerprint: `1fa33f5bdc5f7f48b4bb80b6abe0b0be71d85d9e166d919484e046cba05a4c09`.
- Host: macOS 15.8.1, build `24H32`, `arm64`.
- Rust: `rustc 1.98.0 (88d9e12ae 2026-08-18)`.
- Cargo: `1.98.0 (797e8a9bc 2026-08-05)`.
- Full `just check`: **not started**; the heavy slot remained reserved by the Windows worker.

## Explicit ADB preflight already available

The only configured ADB identity used for the prior read-only inventory was:

- Path: `$HOME/Library/Android/sdk/platform-tools/adb`.
- SHA-256: `1811e253b21b12cbfda7201ebaf86c10e7ddcb5c606a7a81f7c82b4c429c2d3b`.
- Vendor output: Android Debug Bridge `1.0.41`, platform-tools build `37.0.1-15733141`.
- Prior read-only inventory: exactly one authorized `device`; transport ID `15`; model descriptor `PDYM20`; serial intentionally omitted.
- Android model/build values were **not collected**. The approved mgo frame/session path is not connected, and no direct ADB shell/property query was used as a substitute.

## Source-path verification

The following source locations were inspected:

- `crates/mgo-daemon/src/launch_mac/phone_private.rs:18-141` recognizes `frame_next` and `frame_input` and routes them only inside the private launch lane.
- `crates/mgo-daemon/src/launch_mac/phone.rs:19-24, 101-192` duplicates stdin as an authenticated Unix stream and invokes `phone_private::route` while reading newline-delimited stdio requests.
- `crates/mgo-daemon/src/main.rs:754-777` enters that lane only for `--backend phone --stdio --launch local-usb --usb-pin ...`; the launch path returns after consuming the process stdio stream.
- `crates/mgo-daemon/src/http.rs:288-301` handles `/api/rpc` by deserializing `mgo_protocol::Request`. It contains no `frame_next` or `frame_input` route.
- `apps/mgo-desktop/index.html:577-605` defines `offerFrame` and `setInputSink`, but no daemon callback invokes `offerFrame`, and no runtime path installs `setInputSink`.
- `apps/mgo-desktop/index.html:616-630` sends browser requests only to `/api/rpc`; the page has no private frame-lane transport.
- `apps/mgo-desktop/index.html:834-852` sends a frame-bound tap only through the externally installed `inputSink`; with no sink, the tap is disabled/no-op.

The page therefore cannot complete either required path:

```text
daemon frame_next -> FrameReady -> window.mgoConsole.offerFrame
frame-bound tap -> installed sink -> daemon frame_input
```

The private route exists, but it is not reachable from the browser HTTP server or from page JavaScript. The two launch modes are also mutually exclusive: the browser HTTP server serves the normal controller, while the USB B1 lane owns authenticated stdio.

## Safe synthetic and transport checks

Commands and outcomes:

1. `node --test apps/mgo-desktop/console.test.mjs`
   - **PASS: 11 tests, 0 failures.**
   - Offline only; no browser, network, ADB, device frame, or device input.
2. `cargo test -p mgo-daemon launch_mac::frame_tests -- --nocapture`
   - **PASS: 3 tests, 0 failures.**
   - Exact frame key, sequence, credit-generation, transform-generation, and transient base64 behavior only.
3. `git diff --check`
   - **PASS.**
4. `./target/debug/mgo-daemon --backend mock --http 127.0.0.1:38788`, followed by a loopback `GET /api/status`
   - **PASS:** normal browser HTTP server responded with JSON.
5. Against that same mock-only browser HTTP server, a loopback JSON POST to `/api/rpc` with `op=frame_next`
   - **HTTP 400:** `{"ok":false,"data":{"error":{"code":"invalid_request"}}}`.
   - This is the expected proof that the browser HTTP surface does not dispatch the private frame operation; no phone was involved.
6. `./target/debug/mgo-daemon --help`
   - **PASS:** the only documented real USB lane is `--backend phone --stdio --launch local-usb --usb-pin SERIAL TRANSPORT_ID`; no browser bridge option is present.

## Physical acceptance stages

| Stage | Result | Reason |
|---|---|---|
| authorized-device identity | prior read-only inventory only | one authorized device, transport 15, descriptor PDYM20; not acceptance evidence |
| `frame_next -> FrameReady -> offerFrame` | **blocked / unknown** | no browser-to-private-stdio bridge; no screen capture attempted |
| frame-bound tap -> `frame_input` | **blocked / unknown** | no installed server sink and no browser route; no input attempted |
| same-session AI device action | **not run** | physical launch path cannot be shown through the browser session |
| independent `human_takeover` | **not run** | no physical session was started |
| AI rejection after takeover | **not run** | no physical session was started |
| Android model/build via approved mgo path | **not collected** | approved mgo path is the missing connection |

No unknown physical effect was retried because no physical action was issued.

## Required follow-up

Add a narrowly authenticated bridge owned by the daemon/session architecture that:

1. connects the browser console to the same authorized USB daemon session;
2. requests transient `frame_next` data and calls `window.mgoConsole.offerFrame` without persisting pixels;
3. installs a server-owned `setInputSink` callback that forwards only frame-bound requests to that same session's `frame_input`; and
4. preserves runtime claim, fence, grant, and frame-generation revalidation.

Then rerun the physical preflight on the benign controlled surface. Do not substitute direct ADB, scrcpy, a mirror window, or host GUI input.
