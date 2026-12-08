# B1 real frame preflight after CLI fix — 2026-12-08

## Scope and result

The browser-to-same-session bridge was present in the current worktree. The USB launch CLI conflict was fixed in `crates/mgo-daemon/src/main.rs`, and the real authorized Android session reached the daemon bridge.

This evidence confirms the real daemon path through `bridge_open` and `frame_next`, plus fail-closed `frame_input` behavior without a runtime human grant. It does **not** claim complete B1 acceptance. Browser DOM `offerFrame`, accepted human input, AI mutation, independent takeover, and post-takeover AI rejection remain unverified or unexecuted.

The older file `evidence/android-b1-physical-preflight-wiring-blocked-2026-12-08.md` is retained as historical evidence of the pre-bridge blocker.

## Exact identity

- Git HEAD: `fbc04c77088912141470e498a9bab72b9f06b0b1`.
- Post-fix dirty crate-source fingerprint command:

  ```text
  { git diff --name-only; git ls-files --others --exclude-standard; } | LC_ALL=C sort -u | grep '^crates/' | xargs shasum -a 256 | shasum -a 256
  ```

- Post-fix dirty crate-source fingerprint: `b2d038d7c3293051696a36c59601d02188dcba834517a191a748e9e6d30e11ac`.
- Host: macOS `15.8.1`, build `24H32`, `arm64`.
- Rust: `rustc 1.98.0 (88d9e12ae 2026-08-18)`.
- Cargo: `1.98.0 (797e8a9bc 2026-08-05)`.
- `just check`: not started because the heavy slot remained reserved.
- No commit, push, or merge.

## CLI fix

Before the fix, explicit USB launch failed with:

```text
--backend phone does not use --adb-path
```

The opposite configuration, with the path omitted, failed with:

```text
USB launch requires explicit --adb-path, --adb-sha256, and --adb-version
```

The minimal fix makes the phone-mode `--adb-path` rejection apply only when `config.launch.is_none()`. Ordinary phone API mode still rejects the path. USB launch still requires `--adb-path`, `--adb-sha256`, `--adb-version`, `--stdio`, exact `--usb-pin`, and the phone backend.

Regression and focused validation:

- New `phone_usb_launch_accepts_explicit_adb_trust_configuration`: red before the fix, green after the fix.
- `node --test apps/mgo-desktop/console.test.mjs`: **11/11 passed**.
- daemon main tests: **22/22 passed**.
- browser HTTP bridge test: **1/1 passed**.
- fake-ADB authority test: **1/1 passed**.
- phone API tests: **23/23 passed**.
- HTTP console tests: **5/5 passed**.
- `cargo fmt --all -- --check`: passed.
- `git diff --check`: passed.

## Explicit ADB and device inventory

The explicit configured binary was used:

```text
ADB="$HOME/Library/Android/sdk/platform-tools/adb"
"$ADB" version
shasum -a 256 "$ADB"
"$ADB" devices -l
```

Observed:

- ADB `1.0.41`
- platform-tools `37.0.1-15733141`
- SHA-256 `1811e253b21b12cbfda7201ebaf86c10e7ddcb5c606a7a81f7c82b4c429c2d3b`
- exactly one authorized `device`
- current transport ID `1`
- model/product descriptor `PDYM20`
- device descriptor `OP4E21`
- serial intentionally omitted

No direct ADB shell, property query, app launch, input, install, account, message, clipboard, or Feishu operation was used.

## Real daemon frame preflight

A local Unix socketpair parent harness started the repaired daemon with the exact authorized serial and current transport ID. It supplied the explicit ADB path, digest and vendor version. It sent `claim_open` over the daemon's kernel-authenticated stdio socket, then called the daemon-owned loopback HTTP bridge. The session token used by the harness was the valid numeric u64 token `1800000000000000001`, matching the browser page's JSON session reviver requirements.

Command:

```text
python3 -I /tmp/mgo-b1-physical-frame-preflight.py
```

The harness performed no device mutation. It did the following:

1. Read-only authorized-device inventory.
2. Explicit trusted USB daemon startup.
3. Same-session `claim_open`.
4. `bridge_open` for the exact device/session.
5. One real `frame_next` through the loopback bridge.
6. In-memory base64 decode and SHA-256 only.
7. One current-frame `frame_input` request without an active human grant.

Observed result, with raw frame content omitted:

```text
{"authorized_rows":1,"transport_id":1,"bridge_open":true,"frame_next":true,"frame_sequence":1,"credit_generation":1,"transform_generation":1,"pixel_bytes_in_memory":15580,"pixel_sha256_in_memory_only":"c35bacdb98b522206335afa5b9baffd2e4e3352a40749bb747e469cd403af514","frame_input_without_grant":"rejected_human_action_not_authorized","raw_pixels_persisted":false,"device_input_sent":false}
```

The frame generation values were sequence `1`, credit generation `1`, and transform generation `1`. The pixel buffer was used only in memory for the check. `raw_pixels_persisted=false` and `device_input_sent=false`.

## Browser reachability boundary

An Orca embedded-browser attempt to load the live daemon loopback page returned:

```text
ERR_CONNECTION_REFUSED (-102) loading http://127.0.0.1:38792/
```

A shell `curl` request could reach the same port while the harness was alive and received HTTP 200. The browser observation therefore did not prove DOM `offerFrame` consumption. The available evidence distinguishes daemon listener/frame delivery from browser-host loopback reachability. No component frame was upgraded to full mirror acceptance.

The daemon bridge listener is created after trusted ADB validation and session construction inside `launch_mac::phone::serve`, then served on a background thread. The stdio/session loop remains in the parent process. The real frame harness kept the process alive only for the bounded observation window and then closed the socket. No persistent daemon or browser service was left running.

## Acceptance stages

| Stage | Result |
|---|---|
| explicit ADB trust and exact authorized USB binding | verified for this preflight |
| CLI launch configuration | fixed and verified by regression plus real startup |
| same-session `bridge_open` | verified on named authorized device |
| daemon `frame_next` to transient FrameReady | verified on named authorized device |
| browser DOM `offerFrame` | unverified, Orca browser returned `ERR_CONNECTION_REFUSED` |
| frame-bound `frame_input` accepted after human grant | not executed |
| AI device-level action | not executed |
| independent `human_takeover` | not executed |
| AI rejection after takeover | not executed |
| Android model/build through approved mgo path | not collected |

No human grant was fabricated. No app package or controlled surface was guessed. No blind tap or retry was performed.

## Remaining boundary

The evidence supports the real daemon frame-provider and fail-closed generation/authority boundary. It does not support a complete B1 acceptance claim. A future run needs a browser runtime that can reach the daemon's loopback listener, an explicitly approved benign controlled Android surface, and an independently verified human-grant flow before testing accepted input, takeover, and post-takeover AI rejection.
