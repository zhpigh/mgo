# B1 physical preflight — blocked before device actions — 2026-12-08

## Result

**Partially verified; physical mutation path remains unknown / not run.** The first preflight stopped because the browser sink bridge was absent. The bridge integration is now present, and the CLI conflict that blocked USB startup has been fixed with a focused regression. A real authorized USB daemon session then completed `bridge_open → frame_next` and returned one transient frame. The same frame-bound `frame_input` request was rejected before device input because no runtime human grant existed.

The current page contains the frame consumer and browser bridge calls. The daemon contains the authenticated loopback bridge and private `frame_next` / `frame_input` routes. No device input, AI mutation, human takeover, or post-takeover rejection was run because no approved benign controlled app/surface and no runtime human grant were available without guessing or blind tapping.

The required physical path remains unverified:

```text
daemon frame_next → FrameReady → mirror offerFrame
frame-bound tap → server-installed sink → frame_input
```

No direct ADB shell, scrcpy, mirror window, host pointer, host keyboard, GUI workaround, installation, account operation, message operation, clipboard operation, or Feishu operation was used.

## Exact preflight identity

- Git HEAD: `fbc04c77088912141470e498a9bab72b9f06b0b1`.
- Dirty crate-source fingerprint command:

  ```text
  { git diff --name-only; git ls-files --others --exclude-standard; } | LC_ALL=C sort -u | grep '^crates/' | xargs shasum -a 256 | shasum -a 256
  ```

- Pre-fix dirty crate-source fingerprint: `02b7a5592c2b40a4b61b904ab142843338a4bba0629a1d0267e566eeaf50cf7e`.
- Post-fix dirty crate-source fingerprint: `b2d038d7c3293051696a36c59601d02188dcba834517a191a748e9e6d30e11ac`.
- Host command: `sw_vers && uname -m`.
- Host result: macOS `15.8.1`, build `24H32`, `arm64`.
- Rust command: `rustc --version`.
- Rust result: `rustc 1.98.0 (88d9e12ae 2026-08-18)`.
- Cargo command: `cargo --version`.
- Cargo result: `cargo 1.98.0 (797e8a9bc 2026-08-05)`.
- Runnable daemon artifact: `target/debug/mgo-daemon` existed.
- Full gate: `just check` was **not started** because the heavy slot was occupied by the Windows worker.
- No commit, push, or merge was performed.

## Explicit ADB preflight

Only the explicitly configured SDK ADB was inspected. No PATH fallback, `MGO_ADB_PATH`, or alternate executable was used.

- Path command/configuration: `$HOME/Library/Android/sdk/platform-tools/adb`.
- SHA command:

  ```text
  shasum -a 256 "$HOME/Library/Android/sdk/platform-tools/adb"
  ```

- SHA-256 result: `1811e253b21b12cbfda7201ebaf86c10e7ddcb5c606a7a81f7c82b4c429c2d3b`.
- Version command:

  ```text
  "$HOME/Library/Android/sdk/platform-tools/adb" version
  ```

- Version result:

  ```text
  Android Debug Bridge version 1.0.41
  Version 37.0.1-15733141
  Installed as /Users/<user>/Library/Android/sdk/platform-tools/adb
  ```

  The user path is redacted in this evidence.
- Repository trust verifier: `transport::trust::verify_configured_adb`.
- Required USB launch configuration includes explicit `--adb-path`, `--adb-sha256`, and `--adb-version`.

## Authorized/device read-only inventory

The explicit configured binary was queried read-only again:

```text
"$HOME/Library/Android/sdk/platform-tools/adb" devices -l
```

The command started the local ADB server as part of the standard inventory command and observed exactly one authorized row with state `device`:

- transport ID: `1` on this rerun. The earlier preflight observed transport ID `15`.
- model descriptor: `PDYM20`
- product descriptor: `PDYM20`
- device descriptor: `OP4E21`
- serial: intentionally omitted

This inventory is read-only and is not physical acceptance evidence. No `shell`, property query, screen capture, input, install, account, message, clipboard, Feishu, or app-content operation was run.

Android model/build values were **not collected**. The approved mgo frame/session path could not start because CLI validation rejected the required explicit ADB path, and direct ADB property queries were not used as a substitute.

## Source-path verification

The exact source checks were performed with:

```text
rg -n "launch_mac|frame_next|frame_input|setInputSink|offerFrame|mgoConsole|/api/rpc|serve\\(" crates/mgo-daemon apps/mgo-desktop tests examples
rg -n "frame_next|frame_input|offerFrame|setInputSink|/api/rpc" crates/mgo-daemon/src/http.rs crates/mgo-daemon/src/launch_mac/phone_private.rs crates/mgo-daemon/src/launch_mac/phone.rs apps/mgo-desktop/index.html
```

Observed source paths after the bridge integration:

- `crates/mgo-daemon/src/launch_mac/phone_private.rs:18-141` recognizes `frame_next` and `frame_input`.
- `crates/mgo-daemon/src/launch_mac/phone.rs:25-240` defines the authenticated `BrowserBridge` and delegates bridge frame requests to the same `SessionRuntime` and private frame route.
- `crates/mgo-daemon/src/launch_mac/phone.rs:300-404` creates the bridge on the same USB daemon process and loopback listener.
- `crates/mgo-daemon/src/main.rs:433-505` now permits `--adb-path` for USB launch only, while preserving rejection for ordinary phone API mode; the explicit SHA-256 and vendor-version pins remain mandatory for USB launch.
- `crates/mgo-daemon/src/main.rs:754-777` enters this lane for `--backend phone --stdio --launch local-usb --usb-pin ...` and passes the optional loopback HTTP address.
- `crates/mgo-daemon/src/http.rs:14-48,304-326` accepts an optional `RpcBridge` after HTTP host/origin/media checks and dispatches bridge-owned `/api/rpc` bodies.
- `apps/mgo-desktop/index.html:594-606` defines `offerFrame` and `setInputSink`.
- `apps/mgo-desktop/index.html:744-786` opens the browser bridge, polls `frame_next`, offers the transient frame, and installs the frame-bound input sink.
- `apps/mgo-desktop/index.html:834-852` sends a frame-bound tap through the installed sink.

The browser-to-private-session bridge is present in source and passed its focused fake-session test. Physical execution stopped earlier at CLI configuration validation.

## Bridge and launch-gate probes

The earlier mock-only probe used the existing mock daemon and did not contact the phone. It predates the bridge integration and is retained as historical evidence of the former legacy HTTP behavior.

```text
./target/debug/mgo-daemon --backend mock --http 127.0.0.1:38788
curl -fsS "http://127.0.0.1:38788/api/status"
curl -sS -D - -H 'Content-Type: application/json' \
  --data '{"op":"frame_next","request":{"device_id":"usb-phone-1","session_id":"1","stream_id":"stream-1","subscription_id":"sub-1"}}' \
  "http://127.0.0.1:38788/api/rpc"
```

Results:

- `/api/status`: normal mock JSON response, HTTP 200.
- The private `frame_next` JSON sent through browser `/api/rpc`: HTTP 400.

```text
{"ok":false,"data":{"error":{"code":"invalid_request"}}}
```

This historical result is not device evidence.

The current focused bridge test used this exact command:

```text
CARGO_NET_OFFLINE=true CARGO_BUILD_JOBS=2 cargo test --offline --locked -p mgo-daemon --bin mgo-daemon launch_mac::tests::wire::browser_http_bridge_reuses_authorized_session_and_rejects_unbound_input -- --exact --test-threads=1
```

Result: **PASS: 1 test, 0 failures.** It exercised a real loopback HTTP socket and inherited Unix session with fake ADB. It covered successful `bridge_open`, `frame_next`, stale binding refusal, old-frame generation refusal, `frame_input` refusal without a grant, and zero fake-ADB input/launch writes.

The physical launch-gate command used explicit ADB configuration and a redacted device argument:

```text
./target/debug/mgo-daemon --backend phone --stdio --launch local-usb \\
  --usb-pin REDACTED 15 --http 127.0.0.1:38789 \\
  --adb-path "$HOME/Library/Android/sdk/platform-tools/adb" \\
  --adb-sha256 1811e253b21b12cbfda7201ebaf86c10e7ddcb5c606a7a81f7c82b4c429c2d3b \\
  --adb-version 37.0.1-15733141
```

Result for the pre-fix command: **exit 2 before daemon/session startup**.

```text
--backend phone does not use --adb-path
```

The corresponding pre-fix command with the path omitted also exited 2 with:

```text
USB launch requires explicit --adb-path, --adb-sha256, and --adb-version
```

The minimum fix changed only the ordinary phone-mode rejection to apply when `config.launch.is_none()`. USB launch still requires explicit ADB path, SHA-256 and vendor-version pins; ordinary phone API mode still rejects `--adb-path`.

After rebuilding with:

```text
CARGO_NET_OFFLINE=true CARGO_BUILD_JOBS=2 cargo build --offline --locked -p mgo-daemon
```

The same explicit USB launch configuration passed CLI validation and reached the authenticated session check. With stdin deliberately set to `/dev/null` rather than a kernel-authenticated Unix socket, the result was:

```text
exit=2
permission_denied
```

This confirms the CLI conflict is fixed without bypassing the required peer/session authentication. The real preflight then used a socketpair parent harness and reached the trusted USB bridge.

## Real USB read-only frame preflight

The repaired daemon was launched through a local Unix socketpair parent harness. The harness supplied the exact authorized serial and current transport ID from the explicit read-only inventory, then sent `claim_open` over the daemon's authenticated stdio socket. It used the explicit configured ADB path, digest and vendor version. The harness never issued an app launch, input, takeover, shell, property query, or install operation.

Command:

```text
python3 -I /tmp/mgo-b1-physical-frame-preflight.py
```

The harness performed:

1. Read-only `adb devices -l` inventory through the explicit configured ADB.
2. Repaired USB daemon startup with explicit ADB trust pins and a loopback HTTP bridge.
3. Same-session `claim_open` over the kernel-authenticated Unix socketpair, using numeric session token `1800000000000000001` compatible with the page JSON reviver.
4. Browser bridge `bridge_open` for the exact device/session.
5. One real `frame_next` through the loopback bridge.
6. In-memory base64 decode and SHA-256 only; raw pixels were not written, logged or retained after the check.
7. One frame-bound `frame_input` request for the current frame, with no active human grant.

Observed result (raw frame content omitted):

```text
{"authorized_rows":1,"transport_id":1,"bridge_open":true,"frame_next":true,"frame_sequence":1,"credit_generation":1,"transform_generation":1,"pixel_bytes_in_memory":15580,"pixel_sha256_in_memory_only":"c35bacdb98b522206335afa5b9baffd2e4e3352a40749bb747e469cd403af514","frame_input_without_grant":"rejected_human_action_not_authorized","raw_pixels_persisted":false,"device_input_sent":false}
```

This is real named-device daemon frame evidence, but it is not full B1 acceptance. The live Orca embedded-browser attempt could not reach the loopback port and returned `ERR_CONNECTION_REFUSED`, so browser DOM `offerFrame` consumption remains unverified in this physical run. The previously passing offline console tests and loopback bridge test cover the browser consumer and route mechanics synthetically. Accepted human input, AI device mutation, independent takeover, and post-takeover AI rejection were also not run.

## Safe synthetic checks

```text
node --test apps/mgo-desktop/console.test.mjs
```

- **PASS: 11 tests, 0 failures.** Offline mirror consumer tests only. No browser, network, ADB, device frame, or device input.

```text
cargo test -p mgo-daemon launch_mac::frame_tests -- --nocapture
```

- **PASS: 3 tests, 0 failures.** Frame key, sequence, credit-generation, transform-generation, and transient base64 checks only.

```text
CARGO_NET_OFFLINE=true CARGO_BUILD_JOBS=2 cargo test --offline --locked -p mgo-daemon --bin mgo-daemon launch_mac::tests::wire::fake_adb_launch_through_phone_api -- --exact --test-threads=1
```

- **PASS: 1 test, 0 failures.** Existing 27 fake-ADB authority cases completed inside the focused test.

```text
CARGO_NET_OFFLINE=true CARGO_BUILD_JOBS=2 cargo test --offline --locked -p mgo-daemon --lib phone_api -- --test-threads=1
```

- **PASS: 23 tests, 0 failures.** Phone API authority and takeover tests.

```text
CARGO_NET_OFFLINE=true CARGO_BUILD_JOBS=2 cargo test --offline --locked -p mgo-daemon --test http_console -- --test-threads=1
```

- **PASS: 5 tests, 0 failures.** Loopback browser HTTP surface tests.

```text
git diff --check
```

- **PASS.**

```text
./target/debug/mgo-daemon --help
```

- **PASS.** The documented real USB lane is `--backend phone --stdio --launch local-usb --usb-pin SERIAL TRANSPORT_ID`, with the optional loopback `--http` bridge. After the CLI fix, explicit ADB launch validation passed and the process reached peer authentication.

## Acceptance stages

| Stage | Result | Observation |
|---|---|---|
| authorized/device identity | read-only preflight only | one authorized device, current transport `1`, descriptor `PDYM20`; not acceptance evidence |
| browser bridge source and focused fake-session path | **verified synthetically** | `bridge_open`, `frame_next`, frame-generation rejection and no-grant `frame_input` refusal passed |
| real USB daemon startup with explicit ADB trust pins | **verified to authenticated session** | fixed CLI accepted pins; socketpair parent passed peer/session checks and trusted bridge started |
| `daemon frame_next → FrameReady → offerFrame` | **daemon FrameReady verified; browser offer unverified** | real USB `frame_next` returned one transient FrameReady payload; raw pixels were decoded/hash-checked in memory only; Orca browser could not reach loopback (`ERR_CONNECTION_REFUSED`); no persisted frame |
| frame-bound tap → `frame_input` | **verified fail-closed only** | same real frame-bound request returned `human_action_not_authorized`; no grant and no device input |
| same-session AI device action | **not run** | no approved benign controlled app/package was identified; no unknown launch attempted |
| independent `human_takeover` | **not run** | no runtime human grant was available without an approved controlled action/surface |
| AI rejection after takeover | **not run** | no human takeover was performed |
| Android model/build via approved mgo path | **not collected** | current bridge exposes no approved model/build field; no direct ADB property query used |

No unknown physical effect was generated, so no physical action was retried.

## Required follow-up

The CLI contradiction is fixed. Remaining B1 work requires a browser runtime that can reach the daemon's loopback bridge, an explicitly approved benign controlled Android app/surface, and an independent human-grant path. Then rerun browser `offerFrame`, accepted frame-bound human input, same-session AI action, independent `human_takeover`, and post-takeover AI rejection in that exact session.

Do not guess an app package, blind-tap the phone surface, or downgrade to direct ADB, scrcpy, a mirror window, or host GUI input.
