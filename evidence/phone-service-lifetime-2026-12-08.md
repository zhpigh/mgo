# Phone service lifetime vs. one-shot AI launch window — 2026-12-08

## Identity

- Git HEAD: `fbc04c77088912141470e498a9bab72b9f06b0b1` (dirty worktree, branch `zhpigh/local-android-app-launch`).
- rustc/cargo `1.98.0`; macOS SDK 26.2.
- ADB `1.0.41`, platform-tools `37.0.1-15733141`, SHA-256 `1811e253b21b12cbfda7201ebaf86c10e7ddcb5c606a7a81f7c82b4c429c2d3b`.
- Device descriptor `PDYM20` / `OP4E21`, transport ID `2` at run start. Serial omitted.
- `just check`: not run. No commit, push or merge.

## Root cause (before)

- `launch_mac/phone.rs` set `until = now + 12s` and the stdio loop returned `DeadlineExceeded` at `until`; `main.rs` then `exit(2)`, killing the HTTP bridge thread.
- `TakeoverBroker.deadline` was the same boot-time `until`, so no takeover was possible after 12 s.

## Change

- `launch_mac.rs`: `TakeoverBroker.challenge` now stores `(credential, deadline)`; the deadline is set per challenge to request time + 12 s (`TAKEOVER_PRESENCE_WINDOW`). Replay, scope, expiry and presence checks unchanged.
- `launch_mac/phone.rs`:
  - the stdio loop no longer exits at `until`; it ends on stdin EOF (`Ok(0)`) or error, as before;
  - at `until`, a still-pending AI launch is emergency-fenced, matching the former exit-path fence;
  - `SubmitAi` returns `deadline_exceeded` once `until` passes; `Consent`, `UsbLaunch::prepare` and `HumanGuard` stay bound by `until`;
  - `launch_window()` is 12 s, 300 ms only under `#[cfg(test)]` case `short-window`.
- `launch_mac/tests/wire.rs`: new `service_outlives_launch_window_but_ai_launch_and_unbound_input_stay_refused`.
- `mgo-mirror/src/lib.rs`: rustfmt layout only; the `malformed HTTP response: N bytes, head ...` diagnostic text is unchanged.
- No change to shared contracts, grant/fence/claim meaning, scope or routes.

## Regression (isolated targets, `CARGO_BUILD_JOBS=2`)

- `cargo test -p mgo-daemon` (`/tmp/mgo-daemon-target`): **108/108** (80 + 23 + 5 + 0).
- `cargo test -p mgo-mirror` (`/tmp/mgo-mirror-target`): **34/34** (30 + 0 + 3 + 1).
- `cargo fmt -p mgo-daemon -p mgo-mirror --check`: exit 0.
- `git diff --check -- crates/mgo-daemon crates/mgo-mirror`: exit 0.

## Real-phone run

Harness: `python3 -I /tmp/mgo-window-harness/harness.py /tmp/mgo-daemon-target/debug/mgo-daemon` (read-only: `claim_open`, `bridge_open`, `get_backend`, `frame_next` every ~0.5 s, no-grant `frame_input`, one `submit_ai` after 12 s; pixels decoded in memory, length only; no device input; no app launch).

| Check | Result |
|---|---|
| Process alive past 12 s | **yes** (served HTTP replies until 30.8 s) |
| `frame_next` with increasing sequence past 12 s | **yes** until 30.8 s; exact frame count not captured before abort |
| no-grant `frame_input` at >=13 s | refused `human_action_not_authorized` (harness asserts; it would have aborted earlier otherwise) |
| `submit_ai` at >=13 s | refused `deadline_exceeded` (asserted) |
| `get_backend` 200 for >=40 s | **not reached** |
| process exit after stdin close | exit code `0` |

At 30.8 s `frame_next` returned `backend_disconnected`. Immediately afterwards `adb devices -l` listed **no device** on three consecutive probes. The capture path (`transport.rs:282-292`, `adb -s <serial> exec-out screencap -p`) maps a missing device to `TransportDisconnected` -> `backend_disconnected`. This is a device/USB-side disconnect reported fail-closed, not a daemon lifetime limit. The 40 s criterion remains **unverified** until the phone is reconnected and the run repeated.

## Takeover / accepted human input — blocked, not executed

1. The only takeover path is the `stop()` closure, reachable only while an AI SubmitAi is pending with the HumanGuard stop UI; there is no mirror-window or HTTP takeover route.
2. The takeover credential and therefore the grant are `Release`-only (`launch_mac.rs` broker requires exactly `[Release]`; `issue_grant` copies the scope), so `validate_human_action` refuses Tap/Swipe with `ActionNotAllowed`.
3. `Adapter::dispatch_human` requires `human_source`, set only by an AI launch dispatch.

Resolving these needs a scope, route or authority change, which is outside this task's no-shared-contract boundary. Also, AGENTS.md keeps Android read-only until a safe device test is designed. No grant was fabricated and no input was sent.
