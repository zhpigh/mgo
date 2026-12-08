# mgo — Phase 0 prototype

mgo aims to let a human and an AI operate applications on the device running mgo or, with explicit session authorization, on a linked device. A phone or a computer can play either role. See the [product goal](docs/product.md#product-goal) for how human takeover works. The [Phase 1 acceptance checklist](docs/phase1-goals.md) tracks all 42 directions and the four desktop-to-phone pairs required for the first release candidate.

**This is not a usable phone controller yet.** The current runnable vertical slice is a mock-default Rust daemon with lease/fencing, a daemon-backed CLI, an MCP stdio server, and an optional browser observation console prototype. The product's human mirror/input surface is UI-agnostic and must share the daemon session. Android has a read-only probe, an explicit mock contract backend (the default), and a selectable `--backend android` ADB backend that is implemented against public ADB behavior but **unverified against any real device**; it fails closed when adb is unavailable or no authorized device is attached and never falls back to the mock. Real device injection, frames, UI tree and production mirror are not verified. Never let an AI use desktop-window coordinates, host mouse/keyboard automation, or focus-stealing for phone control.

## Current capability

| Level | Meaning | Current result |
|---|---|---|
| L0 | Code path exists | Mock daemon/core, CLI, MCP, browser console and Android tool/device probe |
| L1 | Mock/sandbox tests pass | Lease/fencing, takeover races, human input, transport failures, CLI/MCP/HTTP contracts |
| L2 | Named real device verified | Not reached |
| L3 | Recurrent device regression | Not reached |
| L4 | Released supported product | Not reached |

Android real input/mirror/UI tree: implemented code paths exist in the selectable ADB backend but are unverified against any real device; the default daemon is mock-only. HarmonyOS has an `hdc` transport that is implemented and deterministically tested but not behaviour-verified on hardware; iPhone remains experimental/unverified. Latency values in the project plan are targets, not current claims. See [capability matrix](docs/device-capabilities.md), [HarmonyOS transport evidence](evidence/phase1-harmonyos-hdc-transport-2026-12-06.md), [security](docs/security.md), and [device evidence](evidence/device-probe.md).

## Build and check

Install Rust stable and `just`, then run:

```sh
# Supply a budget derived from actual free space and measured task artifact peak.
MGO_TASK_BUDGET_MIB=<measured-budget> just check
```

`just check` runs disk and resource preflight, caps Cargo/test/CMake/make fan-out at two workers, builds the daemon, CLI and MCP binaries, and runs the unit, privacy, loopback HTTP/CLI/MCP, failure-injection, disk-preflight and deterministic resource-policy tests. Local resource preflight pauses on the thresholds in [RSI / quality evidence](docs/rsi.md#machine-performance-red-line-2026-12-06); hosted CI sets `MGO_RESOURCE_MODE=ci` so shared-runner load is not treated as a local breach. At most one heavy build/test may run machine-wide, so coordinate the slot before invoking `just check` and observe the 2–5 minute cooldown afterward.

## Run the mock daemon

```sh
cargo run -p mgo-daemon -- 127.0.0.1:8787 --http 127.0.0.1:8788
```

Open <http://127.0.0.1:8788/> for the browser console. It is visibly marked **Mock backend / not a real device / no frame stream** and exposes Human/AI/Idle/paused/offline state, human takeover, human device-level input, AI lease controls and redacted responses. The HTTP surface is a local observation/RPC shim, **not MCP**.

The daemon also accepts newline-delimited JSON on loopback TCP. `--stdio` selects stdin/stdout JSON-lines for harness integration. Example request:

```json
{"op":"list_devices"}
```

Every action uses the daemon lease/fence/session contract and the backend trait. Mock coordinates are device-level synthetic coordinates, never desktop coordinates.

## Use the daemon-backed CLI

With the daemon running:

```sh
cargo run -p mgo-cli -- list-devices
cargo run -p mgo-cli -- acquire 30000 demo
cargo run -p mgo-cli -- status
cargo run -p mgo-cli -- takeover
cargo run -p mgo-cli -- human-tap 60 80
```

Use `cargo run -p mgo-cli -- --help` for all commands. `MGO_DAEMON_ADDR` or `--addr` selects the daemon. Text commands read from stdin and do not echo text. Exit codes are `0` success, `1` daemon rejection, `2` usage error and `3` transport failure.

## Use the MCP stdio server

With the daemon running:

```sh
MGO_DAEMON_ADDR=127.0.0.1:8787 cargo run -p mgo-mcp
```

`mgo-mcp` speaks MCP JSON-RPC 2.0 over stdio using protocol version `2024-11-05`. It implements `initialize`, `notifications/initialized`, `ping`, `shutdown`, `tools/list` and `tools/call`. Tools cover device/status/backend reads, AI lease lifecycle, takeover, pause/resume, reconnect, AI execution and human input. Tool results contain redacted daemon responses; free text is not echoed or retained.

## Safety and limitations

Only numeric loopback bind addresses are accepted. The default daemon exposes no real-device controls; `--backend android` selects an implemented-but-unverified ADB backend that fails closed without an authorized device and never falls back to the mock. Tests use mock backends and marker-writing fake `adb`/`scrcpy` commands to prove the mock path performs no real transport calls. Never input sensitive content. No real account/message/data side effect tests were run. Backend cancellation cannot interrupt a backend that ignores its contract. Review exact-head CI and the evidence report before making capability claims.
